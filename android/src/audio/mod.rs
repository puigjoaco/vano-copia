//! Una entrada y una salida por sesión. Un atasco del dispositivo no frena QUIC.
#[cfg(target_os = "android")]
use protocol::jitter;
#[cfg(target_os = "android")]
mod microphone;
#[cfg(target_os = "android")]
pub use microphone::capture;
#[cfg(target_os = "android")]
mod playback;
#[cfg(any(test, target_os = "android"))]
mod queue;
#[cfg(target_os = "android")]
mod speaker;
#[cfg(target_os = "android")]
pub use playback::receive;
#[cfg(all(
    feature = "test-tone",
    target_os = "android",
    target_arch = "x86_64",
    debug_assertions
))]
mod tone;

#[cfg(not(target_os = "android"))]
pub async fn receive(_: &quinn::Connection, _: transport::video::Audio) -> anyhow::Result<()> {
    std::future::pending().await
}

#[cfg(not(target_os = "android"))]
pub fn capture(_: transport::voice::Capture) -> anyhow::Result<()> {
    Ok(())
}
