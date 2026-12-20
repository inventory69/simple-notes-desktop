// Prevents additional console window on Windows in release, DO NOT REMOVE!!
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    // Linux/Wayland WebKit compatibility fixes
    // These must be set BEFORE Tauri/WebKit initializes
    #[cfg(target_os = "linux")]
    {
        // Nur setzen, was nicht schon von außen vorgegeben ist: `WEBKIT_DISABLE_COMPOSITING_MODE=0
        // WEBKIT_DISABLE_DMABUF_RENDERER=0 simple-notes-desktop` schaltet die GPU-Darstellung ein.
        for key in [
            // Fix for GBM/DMABUF errors on Wayland
            "WEBKIT_DISABLE_DMABUF_RENDERER",
            // Fix for compositing issues on Wayland
            "WEBKIT_DISABLE_COMPOSITING_MODE",
            // Disable WebKit network/renderer sandbox — required on some immutable distros
            // (Fedora Silverblue, NixOS) where the AppImage sandbox conflicts with the
            // container runtime and causes EGL_BAD_PARAMETER at startup.
            "WEBKIT_DISABLE_SANDBOX_THIS_IS_DANGEROUS",
            // Prevent GStreamer VA-API probe from touching EGL before WebKit is ready
            "GST_VAAPI_ALL_DRIVERS",
        ] {
            if std::env::var_os(key).is_none() {
                // SAFETY: These env vars must be set before any threads are spawned.
                // This runs at the very start of main(), before Tauri initializes.
                unsafe { std::env::set_var(key, "1") };
            }
        }
    }

    simple_notes_desktop_lib::run()
}
