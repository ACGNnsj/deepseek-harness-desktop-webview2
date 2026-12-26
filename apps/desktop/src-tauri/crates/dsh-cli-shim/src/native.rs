//! Prepare the `asar-native.cjs` preload required by asar-packaged cores.
use std::path::{Path, PathBuf};

pub fn prepare_native_bridge(bin_dir: &Path) -> Result<PathBuf, String> {
    let path = bin_dir.join("asar-native.cjs");
    let source = concat!(
        r#"
{
  const process = require('node:process');
  const match = process.argv[1]?.match(/^(.*?\.asar)(?:[\\/]|$)/i);
  if (match) {
    const archive = require('node:path').resolve(match[1]);
    const fs = (() => { try { return require('original-fs'); } catch { return require('node:fs'); } })();
    const stat = fs.statSync(archive);
    const hash = require('node:crypto').createHash('sha256')
      .update(JSON.stringify([archive, stat.size, stat.mtimeMs, process.versions.electron ?? process.versions.modules, process.arch]))
      .update(require('node:fs').readFileSync(__filename)).digest('hex');
    process.env.DSH_CORE_ARCHIVE = archive;
    process.env.DSH_CORE_NATIVE_CACHE = require('node:path').join(__dirname, '.asar-native', hash);
  }
}
"#,
        include_str!("../../../src/service/core/asar-native.cjs")
    );
    if std::fs::read_to_string(&path).ok().as_deref() != Some(source) {
        std::fs::create_dir_all(bin_dir)
            .and_then(|_| std::fs::write(&path, source))
            .map_err(|error| format!("CORE_NATIVE_BOOTSTRAP_WRITE_FAILED: {error}"))?;
    }
    Ok(path)
}

