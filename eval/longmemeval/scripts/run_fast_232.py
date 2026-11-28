#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""LongMemEval-S fast 232 跨平台复现入口。

与 run_fast_232.ps1 的关系：
  - 本脚本是唯一实现（Linux / macOS / Windows 通用，纯标准库）；
  - PowerShell 脚本只做参数透传，保留给 Windows 习惯用户。

口径（与 configs/fast_232.json 一致）：
  500 实例取前 250，跳过 18 条 abstention，有效 232；3 分片；Top-K=10。
  fast 模式必须使用**非 ML 构建**：cargo build --release --features server

用法：
  python eval/longmemeval/scripts/run_fast_232.py \
    --exe target/release/code-memory-server

  # Windows
  python eval/longmemeval/scripts/run_fast_232.py \
    --exe target/release/code-memory-server.exe

  # 只跑 10 条 smoke（CI / 本地快速验证）
  python eval/longmemeval/scripts/run_fast_232.py --exe ... --max 10
"""

from __future__ import annotations

import argparse
import json
import os
import subprocess
import sys
from pathlib import Path

SCRIPTS = Path(__file__).resolve().parent
EVAL_ROOT = SCRIPTS.parent
REPO_ROOT = EVAL_ROOT.parent.parent
sys.path.insert(0, str(SCRIPTS))

from validate_assets import parse_log  # noqa: E402


def load_json(path: Path) -> dict:
    try:
        return json.loads(path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as exc:
        raise SystemExit(f"无法读取 {path}: {exc}")


def default_exe() -> Path:
    name = "code-memory-server.exe" if os.name == "nt" else "code-memory-server"
    return REPO_ROOT / "target" / "release" / name


def tail(path: Path, lines: int = 20) -> str:
    try:
        content = path.read_text(encoding="utf-8", errors="replace").splitlines()
    except OSError:
        return "（无输出文件）"
    return "\n".join(content[-lines:]) if content else "（输出为空）"


def stop_all(procs: list[tuple[int, subprocess.Popen, Path, Path]]) -> None:
    """中断时先 terminate，超时再 kill，避免残留 sidecar 占用数据目录。"""
    for _index, proc, _report, _stdout in procs:
        if proc.poll() is None:
            proc.terminate()
    for _index, proc, _report, _stdout in procs:
        if proc.poll() is None:
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                proc.kill()


def run_shards(args: argparse.Namespace, exe: Path, data: Path,
               out_dir: Path, data_dir: Path) -> list[tuple[int, Path, Path]]:
    """启动所有分片并等待；返回 (分片号, 报告日志, 标准输出日志)。"""
    out_dir.mkdir(parents=True, exist_ok=True)
    for old in list(out_dir.glob("fast_232_s*.log")) + list(out_dir.glob("fast_232_s*.out")):
        old.unlink()

    env = os.environ.copy()
    # 子进程 stdout 重定向到文件时，Windows 可能按本地代码页写入；统一 UTF-8。
    env["PYTHONIOENCODING"] = "utf-8"

    procs: list[tuple[int, subprocess.Popen, Path, Path]] = []
    failed: list[tuple[int, int, Path]] = []
    try:
        for index in range(args.n_shards):
            report = out_dir / f"fast_232_s{index}.log"
            stdout = out_dir / f"fast_232_s{index}.out"
            cmd = [
                args.python,
                str(SCRIPTS / "lrc_fair_eval_v3.py"),
                "--mode", "fast",
                "--max", str(args.max),
                "--top-k", str(args.top_k),
                "--shard", str(index),
                "--n-shards", str(args.n_shards),
                "--data", str(data),
                "--data-sha256", args.data_sha256,
                "--exe", str(exe),
                # 每片独立数据目录：sidecar 启动时会清空该目录，共用会互相删数据。
                "--data-dir", str(data_dir / f"shard_{index}"),
                "--log", str(report),
                "--max-inject-seconds", str(args.max_inject_seconds),
            ]
            # 每个分片独立 stdout 文件，避免 3 个进程的输出互相穿插。
            with stdout.open("w", encoding="utf-8") as stream:
                proc = subprocess.Popen(
                    cmd,
                    cwd=str(SCRIPTS),
                    stdout=stream,
                    stderr=subprocess.STDOUT,
                    text=True,
                    encoding="utf-8",
                    env=env,
                )
            procs.append((index, proc, report, stdout))
            print(f"shard {index} pid={proc.pid} log={report}", flush=True)

        print(f"launched {len(procs)} shards; waiting...", flush=True)
        for index, proc, _report, stdout in procs:
            code = proc.wait()
            if code != 0:
                failed.append((index, code, stdout))
    except KeyboardInterrupt:
        stop_all(procs)
        raise SystemExit(130)

    if failed:
        for index, code, stdout in failed:
            print(f"[FAIL] shard {index} exit={code}；输出尾部：", flush=True)
            print(tail(stdout), flush=True)
        raise SystemExit(1)

    return [(index, report, stdout) for index, _proc, report, stdout in procs]


def compare(shards: list[dict], expected: dict) -> list[str]:
    """返回偏离项；空列表表示通过。"""
    problems: list[str] = []
    total = sum(item["n"] for item in shards)
    want_n = int(expected.get("n_evaluated", 0))
    if total != want_n:
        problems.append(f"有效实例数 {total} != expected {want_n}")

    session_tol = float(expected.get("tolerance_pp", 1.3)) / 100.0
    turn_tol = float(expected.get("turn_tolerance_pp", 5.2)) / 100.0
    mrr_tol = float(expected.get("mrr_tolerance", 0.04))
    turn_mrr_tol = float(expected.get("turn_mrr_tolerance", 0.05))

    def tolerance(key: str) -> float:
        if key == "session_recall":
            return session_tol
        if key == "turn_recall":
            return turn_tol
        if key == "session_mrr":
            return mrr_tol
        return turn_mrr_tol

    for key, expected_key in [
        ("session_recall", "session_recall_at_10"),
        ("turn_recall", "turn_recall_at_10"),
        ("session_mrr", "session_mrr"),
        ("turn_mrr", "turn_mrr"),
    ]:
        actual = sum(item[key] * item["n"] for item in shards) / total if total else 0.0
        want = float(expected.get(expected_key, 0.0))
        tol = tolerance(key)
        if abs(actual - want) > tol:
            problems.append(f"{expected_key}: actual={actual:.4f} expected={want:.4f} delta>{tol:.4f}")

    # 分题型同样逐项比对，避免 headline 正确但短板漂移。
    agg: dict[str, dict] = {}
    for shard in shards:
        for qtype, values in shard.get("per_type", {}).items():
            bucket = agg.setdefault(
                qtype,
                {"n": 0, "session_recall": 0.0, "turn_recall": 0.0,
                 "session_mrr": 0.0, "turn_mrr": 0.0},
            )
            bucket["n"] += values["n"]
            for key in ("session_recall", "turn_recall", "session_mrr", "turn_mrr"):
                bucket[key] += values[key] * values["n"]

    for qtype, want in expected.get("per_type", {}).items():
        got = agg.get(qtype)
        if not got:
            problems.append(f"缺少题型 {qtype}")
            continue
        if got["n"] != want.get("n"):
            problems.append(f"{qtype} 实例数 {got['n']} != {want.get('n')}")
        for key, expected_key in [
            ("session_recall", "session_recall_at_10"),
            ("turn_recall", "turn_recall_at_10"),
            ("session_mrr", "session_mrr"),
            ("turn_mrr", "turn_mrr"),
        ]:
            actual = got[key] / got["n"] if got["n"] else 0.0
            target = float(want.get(expected_key, 0.0))
            tol = tolerance(key)
            if abs(actual - target) > tol:
                problems.append(
                    f"{qtype} {expected_key}: actual={actual:.4f} expected={target:.4f}"
                )
    return problems


def main() -> int:
    parser = argparse.ArgumentParser(description="LongMemEval-S fast 232 跨平台复现")
    parser.add_argument("--exe", default="", help="code-memory-server 路径（默认 target/release）")
    parser.add_argument("--data", default="", help="longmemeval_s_cleaned.json 路径")
    parser.add_argument("--data-dir", default="", help="每个分片的数据目录")
    parser.add_argument("--out-dir", default="", help="日志输出目录")
    parser.add_argument("--python", default=sys.executable, help="Python 解释器（默认当前解释器）")
    parser.add_argument("--n-shards", type=int, default=3)
    parser.add_argument("--max", type=int, default=250, help="实例数；小于 250 视为 smoke，不做 expected 严格比对")
    parser.add_argument("--top-k", type=int, default=10)
    parser.add_argument("--max-inject-seconds", type=float, default=30.0)
    args = parser.parse_args()

    if args.max < 1:
        raise SystemExit("--max 必须 >= 1")
    if args.n_shards < 1:
        raise SystemExit("--n-shards 必须 >= 1")
    if args.top_k < 1:
        raise SystemExit("--top-k 必须 >= 1")
    if args.max_inject_seconds < 0:
        raise SystemExit("--max-inject-seconds 不能为负数")

    config = load_json(EVAL_ROOT / "configs" / "fast_232.json")
    expected = load_json(EVAL_ROOT / "expected" / "fast_232.json")
    args.data_sha256 = config.get("dataset_sha256", "")

    exe = Path(args.exe).resolve() if args.exe else default_exe()
    data = Path(args.data).resolve() if args.data else EVAL_ROOT / "data" / "longmemeval_s_cleaned.json"
    out_dir = Path(args.out_dir).resolve() if args.out_dir else EVAL_ROOT / "logs"
    data_dir = Path(args.data_dir).resolve() if args.data_dir else EVAL_ROOT / "data_eval" / "fast_232"

    if not exe.is_file():
        raise SystemExit(f"sidecar 不存在: {exe}\n请先构建非 ML 版本：cargo build --release --features server")
    if not data.is_file():
        raise SystemExit(f"数据集不存在: {data}\n请先运行：python eval/longmemeval/scripts/download_data.py")
    if args.max > 250:
        print("[WARN] --max > 250 已超出 232 口径，仅作探索，不与 expected 严格比对。", flush=True)

    shard_logs = run_shards(args, exe, data, out_dir, data_dir)

    shards = []
    for index, report, _stdout in shard_logs:
        if not report.is_file():
            raise SystemExit(f"缺少分片报告: {report}（分片 {index} 可能启动失败）")
        try:
            shards.append(parse_log(report))
        except ValueError as exc:
            # smoke 模式下某个分片可能全是 abstention，没有总体指标；
            # 232 严格模式仍然视为失败。
            if args.max == 250:
                raise SystemExit(f"分片 {index} 报告解析失败: {exc}")
            print(f"[smoke] 分片 {index} 无有效指标，跳过：{exc}", flush=True)

    if not shards:
        print("SMOKE: 没有有效实例（可能全部是 abstention）。", flush=True)
        return 0

    problems = compare(shards, expected) if args.max == 250 else []
    total = int(sum(item["n"] for item in shards))
    print(
        f"AGGREGATE n={total} "
        f"SessionR@10={sum(s['session_recall'] * s['n'] for s in shards) / total:.2%} "
        f"TurnR@10={sum(s['turn_recall'] * s['n'] for s in shards) / total:.2%} "
        f"SessionMRR={sum(s['session_mrr'] * s['n'] for s in shards) / total:.4f} "
        f"TurnMRR={sum(s['turn_mrr'] * s['n'] for s in shards) / total:.4f}",
        flush=True,
    )
    if problems:
        print("FAIL: 指标偏离 expected：", flush=True)
        for problem in problems:
            print(f"  - {problem}", flush=True)
        print("先核对数据集 SHA256、分片清单与构建是否非 ML。", flush=True)
        return 1

    if args.max != 250:
        print("SMOKE: 非 250 口径，已完成运行，但未与 expected 严格比对。", flush=True)
        return 0

    print("PASS: 232 口径复现通过（指标在 expected 容差内）。", flush=True)
    return 0


if __name__ == "__main__":
    sys.exit(main())
