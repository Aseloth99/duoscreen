//! The engine's own texts follow the UI language (duo_core::lang). In its own test binary: the language is one
//! switch for the whole process, and the unit tests next to the code read it in parallel.
use duo_core::crypto::CryptoError;
use duo_core::fec::FecError;
use duo_core::lang::{set_turkish, t, turkish};
use duo_core::wire::WireError;

#[test]
fn error_details_switch_language_with_the_ui() {
    let was = turkish();
    set_turkish(true);
    let v = CryptoError::Version { ours: 1, theirs: 2 }.to_string();
    assert_eq!(v, "sürüm uyuşmuyor: bu bilgisayar 1, diğeri 2; iki tarafı da güncelleyin");
    assert_eq!(WireError(t("ileti çok kısa", "message too short")).to_string(), "bozuk ileti: ileti çok kısa");
    assert_eq!(FecError::NotEnoughShards { have: 3, need: 5 }.to_string(), "3 parça var, 5 gerekli");

    set_turkish(false);
    let v = CryptoError::Version { ours: 1, theirs: 2 }.to_string();
    assert_eq!(v, "version mismatch: this computer 1, the other 2; update both");
    assert_eq!(WireError(t("ileti çok kısa", "message too short")).to_string(), "malformed message: message too short");
    assert_eq!(FecError::NotEnoughShards { have: 3, need: 5 }.to_string(), "3 shards, 5 needed");
    assert_eq!(CryptoError::BadSignature.to_string(), "the signature could not be verified (someone may be in between)");
    set_turkish(was);
}
