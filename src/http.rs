//! Minimal HTTPS GET client built directly on Windows WinHTTP (zero external TLS/HTTP crates).

use crate::to_wide;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
use std::sync::Mutex;
use windows_sys::Win32::Foundation::GetLastError;
use windows_sys::Win32::Networking::WinHttp::*;

const MAX_REDIRECTS: usize = 5;

fn redirect_allowed(from_host: &str, to_host: &str) -> bool {
    let to = to_host.to_ascii_lowercase();
    from_host.eq_ignore_ascii_case(to_host)
        || (from_host.eq_ignore_ascii_case("github.com")
            && to.ends_with(".githubusercontent.com"))
        || (from_host.eq_ignore_ascii_case("fbritoferreira.github.io")
            && to == "gta6.fbritoferreira.com")
}

fn resolve_redirect(current_host: &str, location: &str) -> Option<(String, String)> {
    let loc = location.trim();
    if loc.starts_with("https://") {
        let rest = &loc["https://".len()..];
        let (host, path) = rest.split_once('/')?;
        if host.is_empty() || host.contains(['@', ':', ' ', '\t', '\r', '\n']) {
            return None;
        }
        if path.bytes().any(|b| b == b'\r' || b == b'\n') {
            return None;
        }
        Some((host.to_string(), format!("/{path}")))
    } else if loc.starts_with('/') {
        if loc.starts_with("//") || loc.bytes().any(|b| b == b'\r' || b == b'\n') {
            return None;
        }
        Some((current_host.to_string(), loc.to_string()))
    } else {
        None
    }
}

/// Reusable WinHTTP session (thread-safe per Microsoft WinHTTP docs).
/// When offline mode is enabled, no WinHTTP session is opened and every request
/// fails immediately without touching the network stack.
pub struct HttpClient {
    session: AtomicPtr<core::ffi::c_void>,
    init_lock: Mutex<()>,
    offline: AtomicBool,
}

unsafe impl Send for HttpClient {}
unsafe impl Sync for HttpClient {}

fn open_winhttp_session() -> Result<*mut core::ffi::c_void, String> {
    let agent = to_wide("GTAVIMap-Native/0.1");
    let session = unsafe {
        WinHttpOpen(
            agent.as_ptr(),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            ptr::null(),
            ptr::null(),
            0,
        )
    };
    if session.is_null() {
        return Err("WinHttpOpen failed".into());
    }
    unsafe {
        // Reasonable timeouts: resolve 5s, connect 6s, send 8s, receive 12s
        WinHttpSetTimeouts(session, 5_000, 6_000, 8_000, 12_000);
    }
    Ok(session)
}

impl HttpClient {
    #[cfg(test)]
    pub fn new() -> Result<Self, String> {
        Self::with_offline(false)
    }

    pub fn with_offline(offline: bool) -> Result<Self, String> {
        let session = if offline {
            ptr::null_mut()
        } else {
            open_winhttp_session()?
        };
        Ok(Self {
            session: AtomicPtr::new(session),
            init_lock: Mutex::new(()),
            offline: AtomicBool::new(offline),
        })
    }

    pub fn is_offline(&self) -> bool {
        self.offline.load(Ordering::Acquire)
    }

    pub fn set_offline(&self, offline: bool) {
        self.offline.store(offline, Ordering::Release);
    }

    fn ensure_session(&self) -> Result<*mut core::ffi::c_void, String> {
        let existing = self.session.load(Ordering::Acquire);
        if !existing.is_null() {
            return Ok(existing);
        }
        let _guard = self.init_lock.lock().unwrap_or_else(|e| e.into_inner());
        let existing = self.session.load(Ordering::Acquire);
        if !existing.is_null() {
            return Ok(existing);
        }
        let opened = open_winhttp_session()?;
        self.session.store(opened, Ordering::Release);
        Ok(opened)
    }

    /// Perform an HTTPS GET to `https://{host}{path}` and return the body bytes.
    pub fn get_https(&self, host: &str, path: &str) -> Result<Vec<u8>, String> {
        if self.is_offline() {
            return Err("offline mode".into());
        }
        let session = self.ensure_session()?;
        let mut host = host.to_string();
        let mut path = path.to_string();
        for hop in 0..=MAX_REDIRECTS {
            if self.is_offline() {
                return Err("offline mode".into());
            }
            let host_w = to_wide(&host);
            let path_w = to_wide(&path);
            let verb_w = to_wide("GET");

            let conn = unsafe { WinHttpConnect(session, host_w.as_ptr(), 443, 0) };
            if conn.is_null() {
                return Err(format!("WinHttpConnect failed for {host}"));
            }
            struct HandleGuard(*mut core::ffi::c_void);
            impl Drop for HandleGuard {
                fn drop(&mut self) {
                    if !self.0.is_null() {
                        unsafe { WinHttpCloseHandle(self.0) };
                    }
                }
            }
            let _conn_guard = HandleGuard(conn);

            let req = unsafe {
                WinHttpOpenRequest(
                    conn,
                    verb_w.as_ptr(),
                    path_w.as_ptr(),
                    ptr::null(),
                    ptr::null(),
                    ptr::null_mut(),
                    WINHTTP_FLAG_SECURE,
                )
            };
            if req.is_null() {
                return Err(format!("WinHttpOpenRequest failed for {path}"));
            }
            let _req_guard = HandleGuard(req);
            unsafe {
                // Never auto-send Windows NTLM/Negotiate credentials if an endpoint redirects to intranet.
                let policy = WINHTTP_AUTOLOGON_SECURITY_LEVEL_HIGH;
                WinHttpSetOption(
                    req,
                    WINHTTP_OPTION_AUTOLOGON_POLICY,
                    (&policy as *const u32).cast(),
                    std::mem::size_of::<u32>() as u32,
                );
                // Follow only the redirects handled below, so every hop is checked against the allowlist.
                let redirect = WINHTTP_OPTION_REDIRECT_POLICY_NEVER;
                if WinHttpSetOption(
                    req,
                    WINHTTP_OPTION_REDIRECT_POLICY,
                    (&redirect as *const u32).cast(),
                    std::mem::size_of::<u32>() as u32,
                ) == 0
                {
                    return Err("WinHttpSetOption redirect policy failed".into());
                }
            }

            let sent = unsafe { WinHttpSendRequest(req, ptr::null(), 0, ptr::null(), 0, 0, 0) };
            if sent == 0 {
                let err = unsafe { GetLastError() };
                return Err(format!("WinHttpSendRequest failed ({err}) for {host}{path}"));
            }
            if unsafe { WinHttpReceiveResponse(req, ptr::null_mut()) } == 0 {
                let err = unsafe { GetLastError() };
                return Err(format!("WinHttpReceiveResponse failed ({err}) for {host}{path}"));
            }

            let mut status_code: u32 = 0;
            let mut status_len: u32 = std::mem::size_of::<u32>() as u32;
            unsafe {
                WinHttpQueryHeaders(
                    req,
                    WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                    ptr::null(),
                    (&mut status_code as *mut u32).cast(),
                    &mut status_len,
                    ptr::null_mut(),
                );
            }
            if matches!(status_code, 301 | 302 | 303 | 307 | 308) {
                if hop == MAX_REDIRECTS {
                    return Err("too many redirects".into());
                }
                let mut loc_buf = [0u16; 2048];
                let mut loc_bytes = (loc_buf.len() * 2) as u32;
                let ok = unsafe {
                    WinHttpQueryHeaders(
                        req,
                        WINHTTP_QUERY_LOCATION,
                        ptr::null(),
                        loc_buf.as_mut_ptr().cast(),
                        &mut loc_bytes,
                        ptr::null_mut(),
                    )
                };
                if ok == 0 {
                    return Err(format!("HTTP {status_code} without Location for {host}{path}"));
                }
                let n = ((loc_bytes as usize) / 2).min(loc_buf.len());
                let location = String::from_utf16_lossy(&loc_buf[..n]);
                let location = location.trim_end_matches('\0').trim();
                let (next_host, next_path) = resolve_redirect(&host, location)
                    .ok_or_else(|| format!("unsupported redirect location {location:?}"))?;
                if !redirect_allowed(&host, &next_host) {
                    return Err(format!("redirect to disallowed host {next_host}"));
                }
                host = next_host;
                path = next_path;
                continue;
            }
            if status_code != 200 {
                return Err(format!("HTTP {status_code} for https://{host}{path}"));
            }

            let expected_len: Option<u64> = {
                let mut cl_buf = [0u16; 32];
                let mut cl_bytes = (cl_buf.len() * 2) as u32;
                let ok = unsafe {
                    WinHttpQueryHeaders(
                        req,
                        WINHTTP_QUERY_CONTENT_LENGTH,
                        ptr::null(),
                        cl_buf.as_mut_ptr().cast(),
                        &mut cl_bytes,
                        ptr::null_mut(),
                    )
                };
                if ok != 0 {
                    let n = (cl_bytes as usize) / 2;
                    String::from_utf16_lossy(&cl_buf[..n]).trim().parse::<u64>().ok()
                } else {
                    None
                }
            };
            if let Some(cl) = expected_len {
                if cl > 64 * 1024 * 1024 {
                    return Err("response too large".into());
                }
            }

            let mut out = Vec::new();
            loop {
                let mut avail: u32 = 0;
                if unsafe { WinHttpQueryDataAvailable(req, &mut avail) } == 0 {
                    let err = unsafe { GetLastError() };
                    return Err(format!("WinHttpQueryDataAvailable failed ({err})"));
                }
                if avail == 0 {
                    break;
                }
                let old_len = out.len();
                if old_len.saturating_add(avail as usize) > 64 * 1024 * 1024 {
                    return Err("response too large".into());
                }
                out.resize(old_len + avail as usize, 0);
                let mut read: u32 = 0;
                if unsafe { WinHttpReadData(req, out[old_len..].as_mut_ptr().cast(), avail, &mut read) }
                    == 0
                {
                    let err = unsafe { GetLastError() };
                    return Err(format!("WinHttpReadData failed ({err})"));
                }
                out.truncate(old_len + read as usize);
                if read == 0 {
                    break;
                }
            }
            if let Some(cl) = expected_len {
                if out.len() as u64 != cl {
                    return Err(format!("truncated response: got {} of {cl} bytes", out.len()));
                }
            }
            return Ok(out);
        }
        Err("too many redirects".into())
    }
}

impl Drop for HttpClient {
    fn drop(&mut self) {
        let session = *self.session.get_mut();
        if !session.is_null() {
            unsafe { WinHttpCloseHandle(session) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn to_wide_encodes_utf16_with_nul_terminator() {
        assert_eq!(to_wide(""), vec![0u16]);
        assert_eq!(to_wide("GET"), vec![b'G' as u16, b'E' as u16, b'T' as u16, 0]);
        let wide = to_wide("é✓");
        assert_eq!(&wide[..wide.len() - 1], "é✓".encode_utf16().collect::<Vec<_>>().as_slice());
        assert_eq!(*wide.last().unwrap(), 0);
    }

    #[test]
    fn client_initializes_and_rejects_empty_host_without_network() {
        let client = HttpClient::new().expect("WinHTTP session opens");
        let err = client.get_https("", "/").unwrap_err();
        assert!(err.contains("WinHttpConnect") || err.contains("WinHttpOpen"), "{err}");
    }

    #[test]
    fn offline_client_skips_winhttp_and_blocks_requests() {
        let client = HttpClient::with_offline(true).expect("offline client initializes");
        assert!(client.is_offline());
        assert!(client.session.load(Ordering::Acquire).is_null());
        let err = client.get_https("example.com", "/").unwrap_err();
        assert_eq!(err, "offline mode");
        assert!(client.session.load(Ordering::Acquire).is_null());

        client.set_offline(false);
        assert!(!client.is_offline());
        let err = client.get_https("", "/").unwrap_err();
        assert!(err.contains("WinHttpConnect") || err.contains("WinHttpOpen"), "{err}");
        assert!(!client.session.load(Ordering::Acquire).is_null());
    }

    #[test]
    fn redirects_stay_on_allowed_hosts() {
        assert!(redirect_allowed("github.com", "github.com"));
        assert!(redirect_allowed("github.com", "release-assets.githubusercontent.com"));
        assert!(redirect_allowed("fbritoferreira.github.io", "gta6.fbritoferreira.com"));
        assert!(!redirect_allowed("github.com", "example.com"));
        assert!(!redirect_allowed("raw.githubusercontent.com", "github.com"));
        assert_eq!(
            resolve_redirect("github.com", "https://objects.githubusercontent.com/a/b?c=1"),
            Some(("objects.githubusercontent.com".into(), "/a/b?c=1".into()))
        );
        assert_eq!(
            resolve_redirect("jeanropke.github.io", "/GTAVIMap/data/x.json"),
            Some(("jeanropke.github.io".into(), "/GTAVIMap/data/x.json".into()))
        );
        assert!(resolve_redirect("github.com", "https://user@github.com/x").is_none());
        assert!(resolve_redirect("github.com", "http://github.com/x").is_none());
        assert!(resolve_redirect("github.com", "//evil.com/x").is_none());
    }
}
