//! The capture errors (shown under "Ayrıntı / Details" when sharing stops) follow the UI language. In its own test
//! binary: the language is one switch for the whole process.
use duo_core::lang::{set_turkish, turkish};
use duo_media::capture::CaptureError;

#[test]
fn capture_errors_switch_language_with_the_ui() {
    let was = turkish();
    set_turkish(true);
    assert_eq!(CaptureError::Unavailable.to_string(), "güvenli masaüstü (UAC / kilit ekranı) yakalanamaz");
    assert_eq!(CaptureError::Failed(anyhow::anyhow!("E_FAIL")).to_string(), "ekran yakalanamadı: E_FAIL");
    set_turkish(false);
    assert_eq!(CaptureError::Unavailable.to_string(), "the secure desktop (UAC / lock screen) cannot be captured");
    assert_eq!(CaptureError::Failed(anyhow::anyhow!("E_FAIL")).to_string(), "the screen could not be captured: E_FAIL");
    assert_eq!(
        CaptureError::AccessLost.to_string(),
        "screen capture was interrupted (the display mode or the desktop changed)"
    );
    set_turkish(was);
}
