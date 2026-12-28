#!/usr/bin/env python3
"""Compact log-bundle scanner.

Usage:
  python log_scan.py <folder-or-file> [more paths...] [--max-chars 8000]

Prints a bounded evidence packet instead of raw logs:
inventory, pattern counts, normalized unique anomalies with first/last
occurrence, first anomaly context, and tail. Full logs stay on disk.
"""
import argparse
import json
import collections
import pathlib
import re
import sys

PATTERNS = {
    "error": re.compile(r"\b(error|err|fatal|critical)\b", re.I),
    "fail": re.compile(r"\b(fail|failed|failure)\b", re.I),
    "panic": re.compile(r"\b(panic|exception|traceback|stack trace)\b", re.I),
    "timeout": re.compile(r"\b(timeout|timed out|deadline)\b", re.I),
    "denied": re.compile(r"\b(denied|forbidden|unauthorized|access is denied)\b", re.I),
    "crash": re.compile(r"\b(crash|crashed|abort|segfault|access violation)\b", re.I),
    "warn": re.compile(r"\b(warn|warning)\b", re.I),
}
ANOMALY = re.compile(
    r"\[(ERROR|FATAL|CRITICAL)\]|\b(fatal|panic|exception|traceback|"
    r"timed out|denied|forbidden|crashed|segfault|access violation)\b|"
    r"\b(fail|failed|failure|timeout|crash|abort)\b(?!\s*=\s*0\b)|"
    r"\berrors?\b(?!\s*=\s*0\b)",
    re.I,
)
TS = re.compile(r"\d{4}-\d{2}-\d{2}[T ]\d{2}:\d{2}:\d{2}(?:[.,]\d+)?(?:Z|[+-]\d{2}:?\d{2})?|\d{2}:\d{2}:\d{2}(?:[.,]\d+)?")
HEX = re.compile(r"0x[0-9a-fA-F]+")
NUM = re.compile(r"\b\d+(?:\.\d+)?\b")
PATHISH = re.compile(r"[A-Za-z]:\\[^\s\"']+|/[^\s\"']+")


def normalize(line: str) -> str:
    s = TS.sub("<ts>", line)
    s = HEX.sub("<hex>", s)
    s = PATHISH.sub("<path>", s)
    s = NUM.sub("<n>", s)
    return " ".join(s.split())[:240]


def collect(paths):
    files = []
    for raw in paths:
        p = pathlib.Path(raw)
        if p.is_dir():
            files.extend(sorted(x for x in p.rglob("*") if x.is_file()))
        elif p.is_file():
            files.append(p)
    # Log-like files first; skip obvious binaries by extension.
    skip = {".zip", ".exe", ".dll", ".png", ".jpg", ".jpeg", ".gif", ".db", ".bin", ".dmp"}
    return [f for f in files if f.suffix.lower() not in skip]


def scan_file(path):
    try:
        text = path.read_text(encoding="utf-8", errors="replace")
    except OSError as e:
        return {"path": path, "error": str(e)}
    lines = text.splitlines()
    counts = collections.Counter()
    uniques = {}
    first_anomaly = None
    best_anomaly = None
    best_score = -1
    timestamps = []
    # Config dumps contain comments with warn/error words: inventory only.
    inventory_only = path.name.startswith("env_and_config")
    for i, line in enumerate(lines, 1):
        m = TS.search(line)
        if m:
            timestamps.append(m.group(0))
        if inventory_only:
            continue
        for name, rx in PATTERNS.items():
            if rx.search(line):
                counts[name] += 1
        if ANOMALY.search(line):
            score = 5 if re.search(r"missing decryption|\[ERROR\]|panic|fatal assert", line, re.I) else 3 if re.search(r"access denied|denied", line, re.I) else 1
            if score > best_score:
                best_score = score
                best_anomaly = i
            if first_anomaly is None:
                first_anomaly = i
            key = normalize(line)
            rec = uniques.setdefault(key, {"count": 0, "first": i, "last": i, "sample": line.strip()[:300]})
            rec["count"] += 1
            rec["last"] = i
    return {
        "path": path,
        "bytes": path.stat().st_size,
        "lines": lines,
        "counts": counts,
        "uniques": uniques,
        "first_anomaly": first_anomaly,
        "best_anomaly": best_anomaly,
        "time_range": (timestamps[0], timestamps[-1]) if timestamps else None,
    }


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("paths", nargs="+")
    ap.add_argument("--max-chars", type=int, default=8000)
    ap.add_argument("--context", type=int, default=16, help="lines around first anomaly per file")
    ap.add_argument("--top", type=int, default=12, help="unique anomalies per file")
    args = ap.parse_args()

    out = []
    files = collect(args.paths)
    roots = [pathlib.Path(x) for x in args.paths if pathlib.Path(x).is_dir()]
    def rel(path):
        for root in roots:
            try:
                return str(path.relative_to(root))
            except ValueError:
                pass
        return path.name
    out.append(f"LOG SCAN: {len(files)} file(s)")
    results = [scan_file(f) for f in files]

    out.append("\n## Inventory (files with hits or >10 KB; rest grouped)")
    grouped = collections.Counter()
    for r in results:
        if "error" in r:
            out.append(f"- {r['path']}: ERROR {r['error']}")
            continue
        if not r["counts"] and r["bytes"] <= 10240:
            grouped[r["path"].parent.name] += 1
            continue
        tr = f" time={r['time_range'][0]}..{r['time_range'][1]}" if r["time_range"] else ""
        counts = " ".join(f"{k}={v}" for k, v in r["counts"].most_common()) or "no pattern hits"
        out.append(f"- {rel(r['path'])} bytes={r['bytes']} lines={len(r['lines'])}{tr} {counts}")
    for folder, n in grouped.most_common():
        out.append(f"- {folder}/: {n} small file(s) with no pattern hits")

    for r in results:
        if "error" in r or "status" not in r["path"].name or ".json" not in r["path"].name:
            continue
        try:
            data = json.loads("\n".join(r["lines"]))
        except Exception:
            continue
        keys = ["hooks_installed_count", "hooks_missed_count", "abi_anomaly_count", "hubcap_key_state", "installed", "missed"]
        found = {k: data[k] for k in keys if isinstance(data, dict) and k in data}
        # status may nest counters one level down
        if not found and isinstance(data, dict):
            for v in data.values():
                if isinstance(v, dict):
                    found.update({k: v[k] for k in keys if k in v})
        if found:
            out.append(f"\n## Status summary {rel(r['path'])}: " + " ".join(f"{k}={v}" for k, v in found.items()))

    for r in results:
        if "error" in r or not r["path"].name.startswith("env_and_config"):
            continue
        try:
            data = json.loads("\n".join(r["lines"]))
        except Exception:
            continue
        if not isinstance(data, dict):
            continue
        vc = data.get("vcRedist")
        dll = data.get("dllHealth")
        if not isinstance(vc, dict) and not isinstance(dll, dict):
            continue
        out.append(f"\n## Runtime & DLL health ({rel(r['path'])})")
        if isinstance(vc, dict):
            missing = vc.get("missingDlls") or []
            ver = vc.get("registryVersion") or "none"
            extra = f" missing={missing}" if missing else ""
            out.append(f"- vcRedist: status={vc.get('status')} registry={ver}{extra}")
        if isinstance(dll, dict):
            parts = [
                f"dlls(xinput={dll.get('xinputPresent')},core={dll.get('corePresent')},payload={dll.get('payloadPresent')})",
                f"loaderError={dll.get('loaderErrorPresent')}",
                f"steamPathMatches={dll.get('steamPathMatches')}",
                f"staleMainLog={dll.get('staleRelativeToSteamLogs')}",
            ]
            if dll.get("steamPathMatches") is False and dll.get("mainLogSteamFolder"):
                parts.append(f"loggedSteam={dll.get('mainLogSteamFolder')}")
            out.append("- dllHealth: " + " ".join(parts))
            if dll.get("loaderErrorPreview"):
                preview = " | ".join(str(dll["loaderErrorPreview"]).splitlines())[:240]
                out.append(f"- loaderErrorPreview: {preview}")

    anomaly_results = [r for r in results if "error" not in r and r["uniques"]]
    for r in anomaly_results:
        out.append(f"\n## Anomalies: {rel(r['path'])}")
        top = sorted(r["uniques"].values(), key=lambda x: (-x["count"], x["first"]))[: args.top]
        for rec in top:
            out.append(f"- x{rec['count']} first=L{rec['first']} last=L{rec['last']}: {rec['sample']}")
    # Context for the three most severe files, around their worst anomaly,
    # after every file's anomaly summary has had a chance to fit.
    def severity(r):
        c = r["counts"]
        return c["error"] * 3 + c["fail"] + c["denied"] + c["panic"] * 3 + c["crash"] * 3
    for r in sorted(anomaly_results, key=severity, reverse=True)[:3]:
        fa = r["best_anomaly"] or r["first_anomaly"]
        if not fa:
            continue
        lo = max(1, fa - args.context // 2)
        hi = min(len(r["lines"]), fa + args.context // 2)
        out.append(f"\n### Worst anomaly context {rel(r['path'])} L{lo}-L{hi} (at L{fa})")
        prev = None; run = 0
        for i in range(lo, hi + 1):
            key = normalize(r["lines"][i-1])
            if key == prev:
                run += 1
                continue
            if run:
                out.append(f"  ... same line repeated x{run+1}")
                run = 0
            prev = key
            out.append(f"{i}: {r['lines'][i-1][:300]}")
        if run:
            out.append(f"  ... same line repeated x{run+1}")

    text = "\n".join(out)
    if len(text) > args.max_chars:
        text = text[: args.max_chars] + "\n...[truncated by log_scan max-chars; rerun on a single file or raise --max-chars]"
    print(text)
    return 0


if __name__ == "__main__":
    sys.exit(main())
