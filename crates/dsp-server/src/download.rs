//! Desktop app downloads.
//!
//! ```text
//! GET /download         page with the desktop apps this server carries
//! GET /download/{file}  one app, with this server's address written into it
//! ```
//!
//! The release package puts the apps in `desktop/` next to the web client.
//! Each download gets the address the browser used for this server written
//! into a slot of the binary, so the app offers this server when it starts.

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{Html, IntoResponse, Response};

use crate::http::AppState;

/// Start of the address slot in the desktop app; the address follows,
/// NUL-terminated, in the rest of the slot.
pub const URL_MARKER: &[u8; 21] = b"DSP-PANEL-SERVER-URL:";
pub const URL_SLOT: usize = 256;

/// Apps a server can carry: (file in `desktop/`, label, note).
const APPS: [(&str, &str, &str); 2] = [
    (
        "dsp-panel-desktop-windows-x64.exe",
        "Windows (x64)",
        "Windows 10/11, no installation needed. The app is not signed: if SmartScreen stops it, \
         choose More info → Run anyway.",
    ),
    (
        "dsp-panel-desktop-linux-x64",
        "Linux (x64)",
        "Needs WebKitGTK 4.1 (Debian/Ubuntu: libwebkit2gtk-4.1-0). Make it executable after the \
         download: chmod +x dsp-panel-desktop-linux-x64",
    ),
];

/// The empty slot the desktop app compiles in.
pub const fn url_slot() -> [u8; URL_SLOT] {
    let mut slot = [0u8; URL_SLOT];
    let mut i = 0;
    while i < URL_MARKER.len() {
        slot[i] = URL_MARKER[i];
        i += 1;
    }
    slot
}

/// The address written into `slot` (a static of the running app), if any.
pub fn read_url_slot(slot: &[u8; URL_SLOT]) -> Option<String> {
    // SAFETY: plain read of a valid reference. Volatile, because the bytes
    // are changed in the file after compiling: a normal read of an immutable
    // static may be folded into the empty slot at compile time.
    let bytes = unsafe { std::ptr::read_volatile(slot) };
    let url = &bytes[URL_MARKER.len()..];
    let end = url.iter().position(|&b| b == 0).unwrap_or(url.len());
    std::str::from_utf8(&url[..end]).ok().filter(|u| !u.is_empty()).map(str::to_string)
}

/// Write `url` into the empty slot of an app binary. The marker also occurs
/// as a plain string in the binary (this code is linked into the app), so
/// only a marker followed by an empty slot counts.
pub fn write_url(binary: &mut [u8], url: &str) -> bool {
    let free = URL_SLOT - URL_MARKER.len();
    if url.is_empty() || url.len() >= free {
        return false;
    }
    let mut from = 0;
    while let Some(i) = binary[from..].windows(URL_MARKER.len()).position(|w| w == URL_MARKER) {
        let start = from + i + URL_MARKER.len();
        if binary.get(start..start + free).is_some_and(|rest| rest.iter().all(|&b| b == 0)) {
            binary[start..start + url.len()].copy_from_slice(url.as_bytes());
            return true;
        }
        from = start;
    }
    false
}

/// This server's address as the browser reached it, if the Host header is a
/// plain host[:port].
fn server_url(state: &AppState, headers: &HeaderMap) -> Option<String> {
    let host = headers.get(header::HOST)?.to_str().ok()?;
    let plain = !host.is_empty()
        && host.len() <= 200
        && host.bytes().all(|b| b.is_ascii_alphanumeric() || b".-:[]".contains(&b));
    plain.then(|| format!("{}://{host}", if state.config.tls_enabled { "https" } else { "http" }))
}

fn desktop_dir(state: &AppState) -> std::path::PathBuf {
    state.config.web_root.parent().unwrap_or(&state.config.web_root).join("desktop")
}

pub async fn page(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let dir = desktop_dir(&state);
    let items: String = APPS
        .iter()
        .filter_map(|(file, label, note)| {
            let size = std::fs::metadata(dir.join(file)).ok()?.len();
            Some(format!(
                "<li><a href=\"/download/{file}\" download>{label}</a> <span>{:.1} MB</span><p>{note}</p></li>",
                size as f64 / 1e6
            ))
        })
        .collect();
    // server_url only lets plain host characters through: safe in HTML.
    let target = server_url(&state, &headers)
        .map(|url| format!(" When it starts it offers this server (<code>{url}</code>)."))
        .unwrap_or_default();
    let body = if items.is_empty() {
        "<p>This server has no desktop app: it comes with the release package.</p>".to_string()
    } else {
        format!(
            "<p>The app shows the panel in its own window. It connects to a DSP Panel server or, \
             in standalone mode, runs the panel on the computer itself, without a server.{target}</p><ul>{items}</ul>"
        )
    };
    Html(format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\"><title>Desktop app</title><style>\
         :root{{color-scheme:dark}}body{{background:#0b0d12;color:#e6e9ef;font:15px/1.5 system-ui,\"Segoe UI\",sans-serif;\
         margin:0;padding:32px 16px}}main{{max-width:640px;margin:auto}}a{{color:#4ade80}}p,span{{color:#8b93a7}}\
         ul{{padding:0;list-style:none}}li{{margin:20px 0}}li a{{font-size:18px;font-weight:600}}li p{{margin:4px 0 0}}\
         code{{color:#e6e9ef}}</style></head><body><main><h1>DSP Panel desktop app</h1>{body}\
         <p><a href=\"/\">Back to the panel</a></p></main></body></html>"
    ))
    .into_response()
}

pub async fn file(State(state): State<Arc<AppState>>, Path(file): Path<String>, headers: HeaderMap) -> Response {
    // Only the known names: the path never reaches the file system unchecked.
    if !APPS.iter().any(|(name, ..)| *name == file) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let Ok(mut binary) = tokio::fs::read(desktop_dir(&state).join(&file)).await else {
        return (StatusCode::NOT_FOUND, "This server has no desktop app for this system").into_response();
    };
    // Without a slot or a usable address the app just asks for the server.
    if let Some(url) = server_url(&state, &headers) {
        write_url(&mut binary, &url);
    }
    let mut response = binary.into_response();
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/octet-stream"));
    if let Ok(value) = HeaderValue::from_str(&format!("attachment; filename=\"{file}\"")) {
        headers.insert(header::CONTENT_DISPOSITION, value);
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_into_the_empty_slot_only() {
        static SLOT: [u8; URL_SLOT] = url_slot();
        assert_eq!(read_url_slot(&SLOT), None);

        // The marker as a plain string first (followed by other data), then the slot.
        let mut binary = b"xx".to_vec();
        binary.extend_from_slice(URL_MARKER);
        binary.extend_from_slice(b"other strings");
        let slot_at = binary.len();
        binary.extend_from_slice(&SLOT);
        binary.extend_from_slice(b"tail");

        assert!(write_url(&mut binary, "https://10.0.0.5:8444"));
        let slot: &[u8; URL_SLOT] = binary[slot_at..slot_at + URL_SLOT].try_into().unwrap();
        assert_eq!(read_url_slot(slot).as_deref(), Some("https://10.0.0.5:8444"));
        assert!(binary.ends_with(b"tail"));
        // Already written: no empty slot left.
        assert!(!write_url(&mut binary, "https://other:8444"));
        assert!(!write_url(&mut SLOT.to_vec(), &"x".repeat(URL_SLOT)));
    }
}
