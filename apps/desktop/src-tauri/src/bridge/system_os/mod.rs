//! 浏览器/文件管理器唤起、日志捕获与健康检测。
//!
//! 对外部系统组件的交互：在系统浏览器打开链接、在文件管理器定位/打开目录与
//! 数据目录、复制服务地址到剪贴板；前端与后端日志的透传/读取/清空；以及通过
//! Rust 代理的服务健康检查与运行时环境诊断信息。

mod logs;
mod navigation;
mod runtime;
#[cfg(test)]
mod tests;

pub use logs::*;
pub(crate) use navigation::copy_login_link_for_window;
pub use navigation::*;
pub use runtime::*;
