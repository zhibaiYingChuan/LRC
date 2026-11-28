#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""LongMemEval-S 232 的纯 BM25 同协议基线。

目的：回答“LRC fast 比标准检索强多少”，而不是去跑别人的记忆工具。
协议与 LRC fast 232 完全一致：
  - 同一 250 条选取、跳过 18 条 abstention → 232；
  - 同一会话级 + Turn 级注入（复用 build_memories_fair）；
  - 同一 Top-K=10；
  - 同一 Session/Turn Recall@10 与 MRR 判定。

检索器：标准 BM25（k1=1.5, b=0.75，小写字母数字分词 + 英文停用词），
不调用 LLM、不联网、不依赖 sidecar。

用法：
  python eval/longmemeval/scripts/baseline_bm25.py
  python eval/longmemeval/scripts/baseline_bm25.py --out logs/bm25_232.txt --json expected/bm25_232.json
"""

from __future__ import annotations

import argparse
import json
import math
import re
import statistics
import sys
import time
from collections import Counter, defaultdict
from pathlib import Path

SCRIPTS = Path(__file__).resolve().parent
EVAL_ROOT = SCRIPTS.parent
sys.path.insert(0, str(SCRIPTS))

from lrc_fair_eval_v3 import build_memories_fair  # noqa: E402

TOKEN_RE = re.compile(r"[a-z0-9]+")

# 小英文停用词表；不引入外部依赖，保持基线可复现。
STOPWORDS = {
    "a", "an", "and", "are", "as", "at", "be", "but", "by", "for", "from",
    "had", "has", "have", "he", "her", "his", "i", "in", "is", "it", "its",
    "me", "my", "not", "of", "on", "or", "our", "she", "so", "that", "the",
    "their", "them", "there", "they", "this", "to", "was", "we", "were",
    "what", "when", "where", "which", "who", "will", "with", "you", "your",
}


def tokenize(text: str, keep_stopwords: bool = False) -> list[str]:
    tokens = TOKEN_RE.findall(text.lower())
    if keep_stopwords:
        return [t for t in tokens if len(t) > 1]
    return [t for t in tokens if len(t) > 1 and t not in STOPWORDS]


class BM25:
    """标准 BM25（Okapi），按实例建索引。"""

    def __init__(self, docs: list[str], k1: float = 1.5, b: float = 0.75,
                 idf_mode: str = "bm25", keep_stopwords: bool = False):
        self.k1 = k1
        self.b = b
        self.idf_mode = idf_mode
        self.keep_stopwords = keep_stopwords
        self.doc_tokens = [tokenize(doc, keep_stopwords) for doc in docs]
        self.doc_len = [len(tokens) for tokens in self.doc_tokens]
        self.avgdl = (sum(self.doc_len) / len(self.doc_len)) if self.doc_len else 0.0
        self.tf: list[Counter] = []
        df: Counter = Counter()
        for tokens in self.doc_tokens:
            counts = Counter(tokens)
            self.tf.append(counts)
            df.update(counts.keys())
        n = len(docs)
        if idf_mode == "lrc":
            # 与 src/memory_store.rs 的平滑 IDF 同式：log((N+1)/(df+1)) + 1
            self.idf = {
                term: math.log((n + 1.0) / (freq + 1.0)) + 1.0
                for term, freq in df.items()
            }
        else:
            self.idf = {
                term: math.log(1.0 + (n - freq + 0.5) / (freq + 0.5))
                for term, freq in df.items()
            }

    def top_k(self, query: str, k: int) -> list[int]:
        q_tokens = tokenize(query, self.keep_stopwords)
        if not q_tokens or not self.tf or self.avgdl <= 0:
            return []
        scored: list[tuple[float, int]] = []
        for index, counts in enumerate(self.tf):
            score = 0.0
            norm = self.k1 * (1.0 - self.b + self.b * self.doc_len[index] / self.avgdl)
            for term in q_tokens:
                freq = counts.get(term, 0)
                if freq == 0:
                    continue
                score += self.idf.get(term, 0.0) * (freq * (self.k1 + 1.0)) / (freq + norm)
            scored.append((score, index))
        # 分数降序、文档序号升序，保证确定性。
        scored.sort(key=lambda item: (-item[0], item[1]))
        return [index for _score, index in scored[:k]]


def answer_contents(haystack_sessions: list) -> list[str]:
    contents = []
    for session in haystack_sessions:
        for turn in session:
            if turn.get("has_answer", False):
                content = turn.get("content", "").strip()
                if content:
                    contents.append(content[:80].lower())
    return contents


def evaluate_instance(instance: dict, top_k: int, k1: float, idf_mode: str,
                      keep_stopwords: bool) -> dict:
    haystack_sessions = instance.get("haystack_sessions", [])
    haystack_dates = instance.get("haystack_dates", [])
    haystack_session_ids = instance.get("haystack_session_ids", [])
    answer_session_ids = set(instance.get("answer_session_ids", []))

    batch, _stats = build_memories_fair(
        haystack_sessions, haystack_dates, haystack_session_ids,
        f"bm25_{instance['question_id']}",
    )
    docs = [item["content"] for item in batch]
    tags = [" ".join(item.get("tags", [])) for item in batch]

    started = time.time()
    top = BM25(docs, k1=k1, idf_mode=idf_mode, keep_stopwords=keep_stopwords).top_k(
        instance["question"], top_k
    )
    elapsed = time.time() - started

    session_hit = False
    session_rr = 0.0
    turn_hit = False
    turn_rr = 0.0
    answers = answer_contents(haystack_sessions)

    for rank, index in enumerate(top, 1):
        content = docs[index]
        if not session_hit and any(sid in tags[index] or sid in content for sid in answer_session_ids):
            session_hit = True
            session_rr = 1.0 / rank
        if not turn_hit:
            lowered = content.lower()
            if any(ans and ans in lowered for ans in answers):
                turn_hit = True
                turn_rr = 1.0 / rank

    return {
        "question_type": instance["question_type"],
        "n_memories": len(batch),
        "elapsed": elapsed,
        "session_recall": 1 if session_hit else 0,
        "turn_recall": 1 if turn_hit else 0,
        "session_mrr": session_rr,
        "turn_mrr": turn_rr,
    }


def main() -> int:
    parser = argparse.ArgumentParser(description="LongMemEval-S 232 纯 BM25 同协议基线")
    parser.add_argument("--data", default=str(EVAL_ROOT / "data" / "longmemeval_s_cleaned.json"))
    parser.add_argument("--split", default=str(EVAL_ROOT / "splits" / "fast_232.json"))
    parser.add_argument("--top-k", type=int, default=10)
    parser.add_argument("--k1", type=float, default=1.5, help="BM25 k1（默认 1.5；LRC 快路为 1.2）")
    parser.add_argument("--idf-mode", choices=["bm25", "lrc"], default="bm25",
                        help="IDF 公式：bm25=标准 BM25；lrc=memory_store.rs 的平滑 IDF")
    parser.add_argument("--keep-stopwords", action="store_true",
                        help="保留英文停用词（用于诊断分词差异）")
    parser.add_argument("--out", default=str(EVAL_ROOT / "logs" / "bm25_232.txt"))
    parser.add_argument("--json", default=str(EVAL_ROOT / "expected" / "bm25_232.json"))
    args = parser.parse_args()

    if args.top_k < 1:
        raise SystemExit("--top-k 必须 >= 1")

    data_path = Path(args.data)
    split_path = Path(args.split)
    if not data_path.is_file():
        raise SystemExit(f"数据集不存在: {data_path}\n请先运行：python eval/longmemeval/scripts/download_data.py")
    if not split_path.is_file():
        raise SystemExit(f"分片清单不存在: {split_path}")

    dataset = json.loads(data_path.read_text(encoding="utf-8"))
    split = json.loads(split_path.read_text(encoding="utf-8"))
    selected = [
        dataset[item["index"]]
        for item in split.get("instances", [])
        if not item.get("abstention")
    ]
    if len(selected) != split.get("evaluated"):
        raise SystemExit(
            f"选中实例数 {len(selected)} != 分片清单 evaluated {split.get('evaluated')}"
        )

    results = []
    type_results: dict[str, list[dict]] = defaultdict(list)
    for index, instance in enumerate(selected, 1):
        result = evaluate_instance(
            instance, args.top_k, args.k1, args.idf_mode, args.keep_stopwords
        )
        results.append(result)
        type_results[result["question_type"]].append(result)
        if index % 25 == 0 or index == len(selected):
            print(f"[{index}/{len(selected)}] {instance['question_id']}", flush=True)

    def mean(key: str, items: list[dict]) -> float:
        return statistics.fmean(item[key] for item in items) if items else 0.0

    metrics = {
        "n_evaluated": len(results),
        "session_recall_at_10": mean("session_recall", results),
        "turn_recall_at_10": mean("turn_recall", results),
        "session_mrr": mean("session_mrr", results),
        "turn_mrr": mean("turn_mrr", results),
        "avg_memories": statistics.fmean(item["n_memories"] for item in results),
        "avg_retrieval_seconds": statistics.fmean(item["elapsed"] for item in results),
    }
    per_type = {}
    for qtype, items in sorted(type_results.items()):
        per_type[qtype] = {
            "n": len(items),
            "session_recall_at_10": mean("session_recall", items),
            "turn_recall_at_10": mean("turn_recall", items),
            "session_mrr": mean("session_mrr", items),
            "turn_mrr": mean("turn_mrr", items),
        }

    report = {
        "protocol": "LongMemEval-S fast 232（同协议 BM25 基线）",
        "mode": "bm25-only",
        "description": "同一 250 条选取、跳过 18 条 abstention；会话级 + Turn 级注入；Top-K=10；不调用 LLM。",
        "top_k": args.top_k,
        "n_evaluated": metrics["n_evaluated"],
        "session_recall_at_10": round(metrics["session_recall_at_10"], 4),
        "turn_recall_at_10": round(metrics["turn_recall_at_10"], 4),
        "session_mrr": round(metrics["session_mrr"], 4),
        "turn_mrr": round(metrics["turn_mrr"], 4),
        "per_type": {
            key: {
                "n": value["n"],
                "session_recall_at_10": round(value["session_recall_at_10"], 4),
                "turn_recall_at_10": round(value["turn_recall_at_10"], 4),
                "session_mrr": round(value["session_mrr"], 4),
                "turn_mrr": round(value["turn_mrr"], 4),
            }
            for key, value in per_type.items()
        },
        "retriever": f"BM25 k1={args.k1} b=0.75；小写字母数字分词 + 英文停用词；无 LLM",
        "caveats": [
            "这是标准 BM25 基线，不是 mem0/Zep 等产品基线。",
            "与 LRC fast 共用注入与判定代码，但检索器不同；数字只用于回答“比标准检索强多少”。",
            "baseline 去英文停用词，结果偏保守；LRC 快路保留停用词。",
            "不覆盖端到端问答准确率；LongMemEval 的 QA 指标需要 reader/judge。",
        ],
    }

    lines = []
    lines.append("=" * 70)
    lines.append("LRC LongMemEval BM25-only 基线（v3-fast 同协议）")
    lines.append("=" * 70)
    lines.append(f"  评估实例数: {metrics['n_evaluated']} (跳过 18 条 abstention)")
    lines.append("  错误数: 0")
    lines.append(f"  Top-K: {args.top_k}")
    lines.append("  检索模式: bm25-only")
    lines.append("  注入策略: 会话级 + Turn 级，统一 importance=5（不利用 ground truth）")
    lines.append(f"  平均检索耗时: {metrics['avg_retrieval_seconds']:.4f}s/实例")
    lines.append(f"  平均记忆数/实例: {metrics['avg_memories']:.1f}")
    lines.append("")
    lines.append("总体指标:")
    lines.append(f"  Session Recall@{args.top_k}:  {metrics['session_recall_at_10']:.4f}")
    lines.append(f"  Turn Recall@{args.top_k}:     {metrics['turn_recall_at_10']:.4f}")
    lines.append(f"  Session MRR:             {metrics['session_mrr']:.4f}")
    lines.append(f"  Turn MRR:                {metrics['turn_mrr']:.4f}")
    lines.append("")
    lines.append("按问题类型:")
    lines.append("  问题类型                              数量  Session R@K     Turn R@K  Session MRR     Turn MRR")
    lines.append("  ------------------------------ ----- ------------ ------------ ------------ ------------")
    for qtype, value in sorted(per_type.items()):
        lines.append(
            f"  {qtype:<30} {value['n']:>5} "
            f"{value['session_recall_at_10']:>12.4f} {value['turn_recall_at_10']:>12.4f} "
            f"{value['session_mrr']:>12.4f} {value['turn_mrr']:>12.4f}"
        )
    report_text = "\n".join(lines) + "\n"

    out_path = Path(args.out)
    out_path.parent.mkdir(parents=True, exist_ok=True)
    out_path.write_text(report_text, encoding="utf-8")
    json_path = Path(args.json)
    json_path.parent.mkdir(parents=True, exist_ok=True)
    json_path.write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")

    print(report_text, end="")
    print(f"报告：{out_path}")
    print(f"JSON：{json_path}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
