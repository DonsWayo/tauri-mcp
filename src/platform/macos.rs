use crate::models::ScreenshotResponse;
use crate::{Error, Result};
use image;
use log::info;
use tauri::Runtime;

use crate::desktop::{ScreenshotContext, create_success_response};
use crate::platform::shared::{get_window_title, handle_screenshot_task};
use crate::shared::ScreenshotParams;
use crate::tools::take_screenshot::process_image;

pub async fn take_screenshot<R: Runtime>(
    params: ScreenshotParams,
    window_context: ScreenshotContext<R>,
) -> Result<ScreenshotResponse> {
    let params_clone = params.clone();
    let window_clone = window_context.window.clone();
    let window_label = params
        .window_label
        .clone()
        .unwrap_or_else(|| "main".to_string());

    handle_screenshot_task(move || {
        let window_title = get_window_title(&window_clone)
            .unwrap_or_else(|_| window_label.clone());

        info!("[TAURI-MCP] Looking for window: {} (label: {})", window_title, window_label);

        // Find the window ID via CGWindowListCopyWindowInfo.
        // This does NOT require Screen Recording permission.
        let wid = find_window_id_by_app("nucel")
            .ok_or_else(|| Error::WindowOperationFailed(
                "nucel-app window not found on screen".to_string()
            ))?;

        info!("[TAURI-MCP] Found window WID={}, capturing via screencapture", wid);

        let tmp_path = format!("/tmp/nucel-mcp-ss-{}.png", wid);

        // screencapture -l captures a specific window by CGWindowID.
        // It uses the screencapture binary's own TCC permission, not the app's.
        let status = std::process::Command::new("screencapture")
            .args(["-l", &wid.to_string(), "-x", &tmp_path])
            .status()
            .map_err(|e| Error::WindowOperationFailed(format!("screencapture spawn failed: {}", e)))?;

        if !status.success() {
            return Err(Error::WindowOperationFailed(
                "screencapture returned non-zero exit code".to_string()
            ));
        }

        let png_data = std::fs::read(&tmp_path)
            .map_err(|e| Error::WindowOperationFailed(format!("Failed to read screenshot file: {}", e)))?;
        let _ = std::fs::remove_file(&tmp_path);

        info!("[TAURI-MCP] Captured {} bytes", png_data.len());

        let dynamic_image = image::load_from_memory(&png_data)
            .map_err(|e| Error::WindowOperationFailed(format!("Failed to decode PNG: {}", e)))?;

        process_image(dynamic_image, &params_clone).map(create_success_response)
    }).await
}

/// Enumerate on-screen windows via CGWindowListCopyWindowInfo and return the
/// CGWindowID of the first window whose owner name contains `app_name`.
/// This call does NOT require Screen Recording permission on macOS.
fn find_window_id_by_app(app_name: &str) -> Option<u32> {
    use std::ffi::c_void;

    #[allow(non_camel_case_types)]
    type CGWindowID = u32;
    #[allow(non_camel_case_types)]
    type CGWindowListOption = u32;

    const KCG_WINDOW_LIST_OPTION_ON_SCREEN_ONLY: CGWindowListOption = 1;
    const KCG_NULL_WINDOW_ID: CGWindowID = 0;

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGWindowListCopyWindowInfo(
            option: CGWindowListOption,
            relativeToWindow: CGWindowID,
        ) -> *mut c_void; // CFArrayRef
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFArrayGetCount(arr: *const c_void) -> isize;
        fn CFArrayGetValueAtIndex(arr: *const c_void, idx: isize) -> *const c_void;
        fn CFDictionaryGetValue(dict: *const c_void, key: *const c_void) -> *const c_void;
        fn CFStringGetCStringPtr(s: *const c_void, encoding: u32) -> *const i8;
        fn CFStringGetLength(s: *const c_void) -> isize;
        fn CFStringGetCString(s: *const c_void, buf: *mut i8, buf_size: isize, encoding: u32) -> bool;
        fn CFNumberGetValue(number: *const c_void, the_type: i32, value_ptr: *mut c_void) -> bool;
        fn CFRelease(cf: *const c_void);
    }

    const KCF_STRING_ENCODING_UTF8: u32 = 0x08000100;
    const KCF_NUMBER_SINT32_TYPE: i32 = 3;

    // Build CFString keys using __CFConstantStringClassReference trick via static literals
    // Instead, use a helper that creates a temporary CFString from a Rust str
    fn cf_string_from_str(s: &str) -> *mut c_void {
        unsafe extern "C" {
            fn CFStringCreateWithCString(
                alloc: *const c_void,
                c_str: *const i8,
                encoding: u32,
            ) -> *mut c_void;
        }
        let c = std::ffi::CString::new(s).unwrap();
        unsafe { CFStringCreateWithCString(std::ptr::null(), c.as_ptr(), KCF_STRING_ENCODING_UTF8) }
    }

    fn cf_string_to_rust(s: *const c_void) -> Option<String> {
        if s.is_null() { return None; }
        let mut buf = vec![0i8; 512];
        unsafe {
            if CFStringGetCString(s, buf.as_mut_ptr(), 512, KCF_STRING_ENCODING_UTF8) {
                let c_str = std::ffi::CStr::from_ptr(buf.as_ptr());
                Some(c_str.to_string_lossy().to_string())
            } else {
                None
            }
        }
    }

    let app_lower = app_name.to_lowercase();

    unsafe {
        let list = CGWindowListCopyWindowInfo(
            KCG_WINDOW_LIST_OPTION_ON_SCREEN_ONLY,
            KCG_NULL_WINDOW_ID,
        );
        if list.is_null() { return None; }

        let count = CFArrayGetCount(list);
        let owner_key = cf_string_from_str("kCGWindowOwnerName");
        let number_key = cf_string_from_str("kCGWindowNumber");

        let mut result = None;

        for i in 0..count {
            let dict = CFArrayGetValueAtIndex(list, i);
            if dict.is_null() { continue; }

            let owner_ref = CFDictionaryGetValue(dict, owner_key as *const c_void);
            if let Some(owner) = cf_string_to_rust(owner_ref) {
                if owner.to_lowercase().contains(&app_lower) {
                    let num_ref = CFDictionaryGetValue(dict, number_key as *const c_void);
                    if !num_ref.is_null() {
                        let mut wid: i32 = 0;
                        if CFNumberGetValue(num_ref, KCF_NUMBER_SINT32_TYPE, &mut wid as *mut _ as *mut c_void) {
                            info!("[TAURI-MCP] Found window: owner={} WID={}", owner, wid);
                            result = Some(wid as u32);
                            break;
                        }
                    }
                }
            }
        }

        CFRelease(owner_key as *const c_void);
        CFRelease(number_key as *const c_void);
        CFRelease(list);

        result
    }
}
