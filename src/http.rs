//! Minimal HTTPS GET client built directly on Windows WinHTTP (zero external TLS/HTTP crates).

use std::ptr;
use windows_sys::Win32::Networking::WinHttp::*;

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Reusable WinHTTP session (thread-safe per Microsoft WinHTTP docs).
pub struct HttpClient {
    session: *mut core::ffi::c_void,
}

unsafe impl Send for HttpClient {}
unsafe impl Sync for HttpClient {}

impl HttpClient {
    pub fn new() -> Result<Self, String> {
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
        Ok(Self { session })
    }

    /// Perform an HTTPS GET to `https://{host}{path}` and return the body bytes.
    pub fn get_https(&self, host: &str, path: &str) -> Result<Vec<u8>, String> {
        let host_w = to_wide(host);
        let path_w = to_wide(path);
        let verb_w = to_wide("GET");

        let conn = unsafe { WinHttpConnect(self.session, host_w.as_ptr(), 443, 0) };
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

        let sent = unsafe { WinHttpSendRequest(req, ptr::null(), 0, ptr::null(), 0, 0, 0) };
        if sent == 0 {
            return Err(format!("WinHttpSendRequest failed for {host}{path}"));
        }
        if unsafe { WinHttpReceiveResponse(req, ptr::null_mut()) } == 0 {
            return Err(format!("WinHttpReceiveResponse failed for {host}{path}"));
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
        if status_code != 200 {
            return Err(format!("HTTP {status_code} for https://{host}{path}"));
        }

        let mut out = Vec::new();
        loop {
            let mut avail: u32 = 0;
            if unsafe { WinHttpQueryDataAvailable(req, &mut avail) } == 0 {
                return Err("WinHttpQueryDataAvailable failed".into());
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
                return Err("WinHttpReadData failed".into());
            }
            out.truncate(old_len + read as usize);
            if read == 0 {
                break;
            }
        }
        Ok(out)
    }
}

impl Drop for HttpClient {
    fn drop(&mut self) {
        if !self.session.is_null() {
            unsafe { WinHttpCloseHandle(self.session) };
        }
    }
}
