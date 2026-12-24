//! The app the tests are (app-kit asks the linker for it).
app_kit::app! {
    name: "SampleApp",
    version: "2.0.0",
    identifier: "com.sampleapp.app",
    shortcut_id: "SampleApp.App",
    env: "SAMPLEAPP",
    events: "sa",
    language: || "tr".into(),
}
