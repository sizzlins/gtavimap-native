//! Minimal HTTPS GET client built directly on Windows WinHTTP (zero external TLS/HTTP crates).

use std::ptr;
use windows_sys::Win32::Foundation::GetLastError;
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
        unsafe {
            // Never auto-send Windows NTLM/Negotiate credentials if an endpoint redirects to intranet.
            let policy = WINHTTP_AUTOLOGON_SECURITY_LEVEL_HIGH;
            WinHttpSetOption(
                req,
                WINHTTP_OPTION_AUTOLOGON_POLICY,
                (&policy as *const u32).cast(),
                std::mem::size_of::<u32>() as u32,
            );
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
}
