//! DuoScreen engine: everything between the UI and the media crate. Sockets, discovery, the encrypted control
//! channel, pairing, the sender and receiver pipelines with their watchdogs, and the status the UI shows.
//!
//! The protocol half (control channel, pairing, discovery, "Kodla Bağlan", the media socket, the status) builds on
//! every platform; the Android receiver (`crates/duo-android`) uses it. The pipelines that capture, encode, decode and
//! show pictures with Windows' own media stack (`duo-media`) build on Windows only.
#[cfg(windows)]
pub mod audio;
pub mod channel;
#[cfg(windows)]
pub mod clipshare;
pub mod clock;
pub mod codelink;
#[cfg(windows)]
pub mod diagnostics;
pub mod discovery;
#[cfg(windows)]
pub mod extend;
#[cfg(windows)]
pub mod files;
pub mod history;
#[cfg(windows)]
pub mod keystore;
#[cfg(windows)]
pub mod linktest;
#[cfg(windows)]
pub mod loopback;
pub mod net;
#[cfg(windows)]
pub mod presentation;
#[cfg(windows)]
pub mod receiver;
pub mod rendezvous;
pub mod status;
pub mod transport;
pub mod udpstream;
pub mod wol;
#[cfg(windows)]
pub mod sender;
#[cfg(windows)]
pub mod service;
pub mod session;

/// Tests that bind the shared test ports (39646-39647) take this lock, so they never run at the same time.
#[cfg(test)]
pub(crate) fn port_lock() -> std::sync::MutexGuard<'static, ()> {
    static L: std::sync::Mutex<()> = std::sync::Mutex::new(());
    L.lock().unwrap_or_else(|e| e.into_inner())
}
