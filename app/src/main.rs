// No console window in release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    #[cfg(target_os = "windows")]
    {
        // `--lens <island window>`: the Google Lens helper (the only process that loads WebView2).
        let mut args = std::env::args().skip(1);
        match args.next().as_deref() {
            Some("--lens") => {
                let owner = args.next().and_then(|a| a.parse().ok()).unwrap_or(0);
                std::process::exit(pebl_lib::native::lenshost::run(owner));
            }
            // The elevated Full Drive search helper (search/win/helper.rs).
            Some("--index-helper") => std::process::exit(pebl_lib::search::win::helper::main(args)),
            _ => {}
        }
        pebl_lib::native::run();
    }
}
