//! Studio client. No publisher or report upload.
pub mod catalog;
pub mod download;
pub mod engine;
pub mod install;
pub mod recover;
mod resume;
pub mod saves;
pub mod storage;
#[path = "../../../launcher/src-tauri/src/vault.rs"]
pub mod vault;
pub mod updater;
