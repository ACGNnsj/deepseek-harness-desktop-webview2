use crate::app_services::{ensure_services};
use crate::{AppHandle, Webview};
use std::sync::{Arc, Mutex, atomic::{AtomicU64, Ordering}};
use tauri::Manager;
use tauri_specta::Event as _;
use tauri::{Emitter, Runtime, Url, webview::DownloadEvent};
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_opener::OpenerExt;
use crate::config;
use crate::desktop::payload::DownloadFinishedPayload;

mod focus;
mod guest;
mod harness;
mod remote;
#[cfg(test)]
mod tests;

pub use focus::*;
pub use crate::service::workflow::{operation_window, shell_window};
pub use guest::*;
pub use harness::*;
pub use remote::*;
