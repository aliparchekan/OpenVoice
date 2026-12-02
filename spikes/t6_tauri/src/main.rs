extern "C" {
    fn start_monitor();
}

fn main() {
    tauri::Builder::default()
        .setup(|_| {
            // AppKit installs the modifier monitor on the UI thread.
            unsafe { start_monitor() };
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("Tauri startup failed");
}
