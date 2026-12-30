//! 依赖安装、自愈与 Harness 服务生命周期管理。
//!
//! 覆盖三块：依赖（打包 Harness / pnpm / npm CLI）的安装与「记录滞后」自愈、
//! 更新检查与目录修复判定、以及 Harness 服务进程的启停与运行时就绪判断。

mod install;
mod runtime;
#[cfg(test)]
mod tests;
mod update;

pub use install::*;
pub use runtime::*;
pub use update::*;
