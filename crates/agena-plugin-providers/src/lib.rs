//! Official AI vendor tool plugins (OpenAI/ChatGPT, Claude, Gemini) and their
//! shared service, realtime, upload, and cloud-media helpers.

#![recursion_limit = "256"]

pub mod chatgpt;
pub mod claude;
mod cloud_media;
pub mod gemini;
pub mod official_service;
pub mod provider_api;

#[cfg(test)]
mod provider_connection_tests;

#[cfg(test)]
struct TestDirectory(std::path::PathBuf);

#[cfg(test)]
impl TestDirectory {
    fn new() -> Self {
        let path = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("agena-provider-test-{}", uuid::Uuid::new_v4()));
        agena_storage_layout::secure_directory(&path).unwrap();
        Self(path)
    }
}

#[cfg(test)]
impl Drop for TestDirectory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
