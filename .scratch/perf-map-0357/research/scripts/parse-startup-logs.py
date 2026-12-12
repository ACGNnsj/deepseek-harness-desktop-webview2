#!/usr/bin/env python3
# Parse STARTUP_BOOT / STARTUP_STEP marks from desktop.log files (same口径 as baselines/20261209-061707-startup-none).
# Usage: python parse-startup-logs.py <log-file> [...]
import re, sys, json, statistics

BOOT = re.compile(r'STARTUP_BOOT: name=(\w+) elapsed_ms=(\d+)')
STEP = re.compile(r'STARTUP_STEP (\w+)_ms=(\d+)')

def parse(path):
    boots, steps = {}, []
    with open(path, encoding='utf-8', errors='replace') as f:
        for line in f:
            m = BOOT.search(line)
            if m: boots[m.group(1)] = int(m.group(2))
            s = STEP.search(line)
            if s: steps.append((s.group(1), int(s.group(2))))
    return {'file': path, 'boot': boots, 'steps': steps}

def main():
    rows = [parse(p) for p in sys.argv[1:]]
    for r in rows: print(json.dumps(r, ensure_ascii=False))
    for name in ('logger_ready', 'context_ready'):
        vals = [r['boot'][name] for r in rows if name in r['boot']]
        if vals:
            print(f"{name}: n={len(vals)} min={min(vals)} median={statistics.median(vals)} mean={statistics.mean(vals):.1f} max={max(vals)} values={vals}")
    named = {}
    for r in rows:
        for k, v in r['steps']: named.setdefault(k, []).append(v)
    for k in sorted(named):
        vals = named[k]
        print(f"step {k}: n={len(vals)} median={statistics.median(vals)} values={vals}")

if __name__ == '__main__': main()
