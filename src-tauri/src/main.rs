// No console window in release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    app_kit::libraries::from_windows_only();
    duoscreen_lib::run()
}
