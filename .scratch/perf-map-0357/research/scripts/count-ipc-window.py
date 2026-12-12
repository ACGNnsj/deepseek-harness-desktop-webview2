#!/usr/bin/env python3
# Static IPC-window accounting for setting writes and frontend logs on the 93f8fb78 baseline.
# Counts invoke() call sites a single setting.update() can trigger in the same window,
# and log_frontend_batch flush behavior. Reads source only; modifies nothing.
import re, sys, pathlib

ROOT = pathlib.Path(sys.argv[1]) if len(sys.argv) > 1 else pathlib.Path('apps/desktop')

def read(p):
    f = ROOT / p
    return f.read_text(encoding='utf-8') if f.exists() else ''

store = read('src/store/modules/setting/store.ts')
logger = read('src/utils/logger.ts')
setting_rs = read('src-tauri/src/config/setting.rs')
logger_rs = read('src-tauri/src/logger/mod.rs')

print('store invokes', re.findall(r"invoke(?:<[^>]+>)?\('([a-z_]+)'", store))
print('logger invokes', re.findall(r"invoke\('([a-z_]+)'", logger))
m = re.search(r'FLUSH_DELAY_MS = (\d+)', logger); print('FLUSH_DELAY_MS', m.group(1) if m else '?')
m = re.search(r'FLUSH_MAX_ENTRIES = (\d+)', logger); print('FLUSH_MAX_ENTRIES', m.group(1) if m else '?')
print('emit_setting calls in setting.rs', len(re.findall(r'emit_setting\(app_handle', setting_rs)))
print('invoke log_frontend_batch sites', len(re.findall(r"invoke\('log_frontend_batch'", logger)))
print('invoke log_frontend singular sites', len(re.findall(r"invoke\('log_frontend'", logger)))
print('f.flush() sites in logger/mod.rs', len(re.findall(r'f\.flush\(\)', logger_rs)))
print('f.metadata() sites in logger/mod.rs', len(re.findall(r'f\.metadata\(\)', logger_rs)))
print('append_bytes mentions in logger/mod.rs', len(re.findall(r'append_bytes', logger_rs)))
