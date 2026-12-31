//! 依赖安装、自愈与 Harness 服务生命周期管理（薄 IPC adapter 层）。

mod install;
mod runtime;
mod update;

pub use install::*;
pub use runtime::*;
pub use update::*;
