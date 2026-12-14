//! The Windows request pipe is owned by one timed async operation. Dropping
//! it cancels pending I/O and closes the handle, including a blocked write.

use std::future::Future;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use super::{ServiceError, EXPECTED_CLIENT_LOCATION, MAX_FRAME_BYTES};

#[cfg(windows)]
pub(super) async fn transact(
    endpoint: &str,
    body: &[u8],
    timeout: Duration,
    handshake: bool,
) -> Result<Vec<u8>, ServiceError> {
    // Retain the caller's existing one-second scheduling margin. Opening,
    // sending and receiving share this deadline; progress never resets it.
    within_deadline(timeout + Duration::from_secs(1), async {
        let pipe = open_pipe(endpoint).await?;
        exchange(pipe, body, handshake).await
    })
    .await
}

async fn within_deadline(
    timeout: Duration,
    operation: impl Future<Output = Result<Vec<u8>, ServiceError>>,
) -> Result<Vec<u8>, ServiceError> {
    tokio::time::timeout(timeout, operation)
        .await
        .map_err(|_| ServiceError::Unavailable("service call timed out".into()))?
}

#[cfg(windows)]
async fn open_pipe(endpoint: &str) -> Result<OwnedPipe, ServiceError> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, IntoRawHandle, OwnedHandle};
    use tokio::net::windows::named_pipe::NamedPipeClient;
    use windows_sys::Win32::Foundation::{ERROR_PIPE_BUSY, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAG_OVERLAPPED, OPEN_EXISTING, SECURITY_IDENTIFICATION,
        SECURITY_SQOS_PRESENT,
    };

    let wide: Vec<u16> = OsStr::new(endpoint)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        // Match Tokio `ClientOptions::new().open` parameters (byte mode,
        // `OPEN_EXISTING`, `dwShareMode = 0`, `FILE_FLAG_OVERLAPPED |
        // SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION`) while requesting
        // `PIPE_CLIENT_DESIRED_ACCESS` instead of `GENERIC_READ | GENERIC_WRITE`
        // (which implicitly asks for `0x0004` `FILE_CREATE_PIPE_INSTANCE`).
        // SAFETY: `wide` is NUL-terminated and valid across the call.
        let raw = unsafe {
            CreateFileW(
                wide.as_ptr(),
                super::PIPE_CLIENT_DESIRED_ACCESS,
                0,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                std::ptr::null_mut(),
            )
        };
        if raw == INVALID_HANDLE_VALUE {
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() == Some(ERROR_PIPE_BUSY as i32)
                && tokio::time::Instant::now() < deadline
            {
                tokio::time::sleep(Duration::from_millis(50)).await;
                continue;
            }
            return Err(ServiceError::Unavailable(format!(
                "open pipe {endpoint}: {error}"
            )));
        }
        // SAFETY: `raw` is a fresh overlapped handle owned exclusively here.
        // `OwnedHandle` guarantees cleanup until `into_raw_handle` transfers
        // ownership into `NamedPipeClient::from_raw_handle` (which immediately
        // wraps it in `mio::NamedPipe`, closing it even if IOCP registration fails).
        let handle = unsafe { OwnedHandle::from_raw_handle(raw as _) };
        let pipe = unsafe { NamedPipeClient::from_raw_handle(handle.into_raw_handle()) }.map_err(
            |error| ServiceError::Unavailable(format!("register pipe {endpoint}: {error}")),
        )?;
        let owned = OwnedPipe(pipe);
        super::verify_pipe_owner(owned.0.as_raw_handle(), endpoint)?;
        return Ok(owned);
    }
}

// Mio deliberately leaves queued writes running when NamedPipeClient drops.
// Explicit cancellation is required even after write_all returned: it may
// only have queued the request, retaining the handle until the peer reads it.
#[cfg(windows)]
struct OwnedPipe(tokio::net::windows::named_pipe::NamedPipeClient);

#[cfg(windows)]
impl Drop for OwnedPipe {
    fn drop(&mut self) {
        use std::os::windows::io::AsRawHandle;
        // SAFETY: the client still owns this valid handle. A null OVERLAPPED
        // cancels all its pending I/O; Mio retains its buffers until the
        // completion arrives. Normal field drop then releases the client.
        // ERROR_NOT_FOUND is expected when no operation remains outstanding.
        unsafe {
            windows_sys::Win32::System::IO::CancelIoEx(
                self.0.as_raw_handle() as _,
                std::ptr::null(),
            );
        }
    }
}

#[cfg(windows)]
impl AsyncRead for OwnedPipe {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.0).poll_read(cx, buf)
    }
}

#[cfg(windows)]
impl AsyncWrite for OwnedPipe {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        std::pin::Pin::new(&mut self.0).poll_write(cx, buf)
    }
    fn poll_flush(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.0).poll_flush(cx)
    }
    fn poll_shutdown(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.0).poll_shutdown(cx)
    }
}

/// Same framing and EOF classification as the synchronous Unix exchange.
/// Own the stream so a deadline drops it, rather than a detached I/O worker.
async fn exchange<S: AsyncRead + AsyncWrite + Unpin>(
    mut stream: S,
    body: &[u8],
    handshake: bool,
) -> Result<Vec<u8>, ServiceError> {
    let write =
        |error: std::io::Error| ServiceError::Unavailable(format!("write request: {error}"));
    stream
        .write_all(&(body.len() as u32).to_be_bytes())
        .await
        .map_err(write)?;
    stream.write_all(body).await.map_err(write)?;
    stream.flush().await.map_err(write)?;

    let mut length = [0u8; 4];
    let mut filled = 0;
    while filled < length.len() {
        match stream.read(&mut length[filled..]).await {
            Ok(0) if filled == 0 && handshake => {
                return Err(ServiceError::Rejected(format!(
                    "SERVICE_CLIENT_REJECTED: the service closed the connection without answering; \
                     it only accepts the app installed at its expected location ({EXPECTED_CLIENT_LOCATION})"
                )))
            }
            Ok(0) => {
                return Err(ServiceError::Protocol(format!(
                    "SERVICE_PROTOCOL: connection closed after {filled} of 4 length bytes"
                )))
            }
            Ok(read) => filled += read,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => {
                return Err(ServiceError::Unavailable(format!(
                    "read response length: {error}"
                )))
            }
        }
    }
    let length = u32::from_be_bytes(length) as usize;
    if length > MAX_FRAME_BYTES {
        return Err(ServiceError::Protocol(format!(
            "SERVICE_PROTOCOL: response too large: {length}"
        )));
    }
    let mut body = vec![0u8; length];
    stream.read_exact(&mut body).await.map_err(|error| {
        if error.kind() == std::io::ErrorKind::UnexpectedEof {
            ServiceError::Protocol(format!(
                "SERVICE_PROTOCOL: response body truncated ({length} bytes expected): {error}"
            ))
        } else {
            ServiceError::Unavailable(format!("read response body: {error}"))
        }
    })?;
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{duplex, DuplexStream};

    const DEADLINE: Duration = Duration::from_millis(100);

    fn assert_timeout(result: Result<Vec<u8>, ServiceError>) {
        assert!(
            matches!(result, Err(ServiceError::Unavailable(ref detail)) if detail == "service call timed out"),
            "{result:?}"
        );
    }

    async fn request(server: &mut (impl AsyncRead + Unpin)) {
        let mut bytes = [0u8; 6];
        server.read_exact(&mut bytes).await.unwrap();
        assert_eq!(bytes, [0, 0, 0, 2, b'{', b'}']);
    }

    async fn assert_closed(server: &mut DuplexStream) {
        let mut rest = Vec::new();
        tokio::time::timeout(Duration::from_secs(1), server.read_to_end(&mut rest))
            .await
            .expect("timed-out transaction retained its stream")
            .unwrap();
    }

    #[tokio::test]
    async fn a_missing_or_partial_header_times_out_and_closes_the_stream() {
        for prefix in [vec![], vec![0, 0]] {
            let (client, mut server) = duplex(64);
            let exchange = within_deadline(DEADLINE, exchange(client, b"{}", true));
            let service = async {
                request(&mut server).await;
                server.write_all(&prefix).await.unwrap();
                assert_closed(&mut server).await;
            };
            let (result, ()) = tokio::join!(exchange, service);
            assert_timeout(result);
        }
    }

    #[tokio::test]
    async fn a_partial_body_times_out_and_closes_the_stream() {
        let (client, mut server) = duplex(64);
        let exchange = within_deadline(DEADLINE, exchange(client, b"{}", false));
        let service = async {
            request(&mut server).await;
            server.write_all(&[0, 0, 0, 4, 1, 2]).await.unwrap();
            assert_closed(&mut server).await;
        };
        let (result, ()) = tokio::join!(exchange, service);
        assert_timeout(result);
    }

    #[tokio::test]
    async fn a_blocked_request_write_times_out_and_closes_the_stream() {
        // The peer never drains even the complete request header.
        let (client, mut server) = duplex(2);
        assert_timeout(within_deadline(DEADLINE, exchange(client, b"{}", false)).await);
        assert_closed(&mut server).await;
    }

    #[tokio::test]
    async fn cancelling_the_caller_closes_the_stream_without_waiting_for_its_deadline() {
        let (client, mut server) = duplex(64);
        let task = tokio::spawn(within_deadline(
            Duration::from_secs(30),
            exchange(client, b"{}", false),
        ));
        request(&mut server).await;
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        assert_closed(&mut server).await;
    }

    #[tokio::test]
    async fn response_progress_does_not_extend_the_total_deadline() {
        let (client, mut server) = duplex(64);
        let exchange = within_deadline(DEADLINE, exchange(client, b"{}", false));
        let service = async {
            request(&mut server).await;
            server.write_all(&[0, 0, 16, 0]).await.unwrap();
            let mut sent = 0;
            while server.write_all(&[1]).await.is_ok() {
                sent += 1;
                tokio::time::sleep(Duration::from_millis(10)).await;
                assert!(sent < 100, "progress reset the total deadline");
            }
            assert_closed(&mut server).await;
        };
        let (result, ()) = tokio::join!(exchange, service);
        assert_timeout(result);
    }

    async fn response(bytes: &[u8], handshake: bool) -> Result<Vec<u8>, ServiceError> {
        let (client, mut server) = duplex(64);
        let service = async {
            request(&mut server).await;
            for byte in bytes {
                server.write_all(&[*byte]).await.unwrap();
            }
            drop(server);
        };
        let (result, ()) = tokio::join!(
            within_deadline(Duration::from_secs(1), exchange(client, b"{}", handshake)),
            service
        );
        result
    }

    #[tokio::test]
    async fn a_complete_response_keeps_the_existing_wire_format() {
        assert_eq!(
            response(&[0, 0, 0, 2, b'{', b'}'], false).await.unwrap(),
            b"{}"
        );
    }

    #[tokio::test]
    async fn closed_and_oversized_responses_keep_their_existing_classification() {
        assert!(matches!(
            response(&[], true).await,
            Err(ServiceError::Rejected(_))
        ));
        for (bytes, handshake) in [
            (vec![], false),
            (vec![0, 0], true),
            (vec![0, 0, 0, 9, b'{'], true),
        ] {
            assert!(matches!(
                response(&bytes, handshake).await,
                Err(ServiceError::Protocol(_))
            ));
        }
        let too_big = (MAX_FRAME_BYTES as u32 + 1).to_be_bytes();
        assert!(matches!(
            response(&too_big, false).await,
            Err(ServiceError::Protocol(_))
        ));
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn native_pipe_success_and_handshake_rejection_keep_the_protocol() {
        use tokio::net::windows::named_pipe::ServerOptions;
        for (reply, handshake) in [(true, false), (false, true), (false, false)] {
            let endpoint = format!(r"\\.\pipe\ppvpn-frame-test-{}", uuid::Uuid::new_v4());
            let mut server = ServerOptions::new()
                .first_pipe_instance(true)
                .create(&endpoint)
                .unwrap();
            let transaction = transact(&endpoint, b"{}", Duration::from_secs(1), handshake);
            let service = async {
                server.connect().await.unwrap();
                request(&mut server).await;
                if reply {
                    server.write_all(&[0, 0, 0, 2, b'{', b'}']).await.unwrap();
                    // Keep the response available until the client consumes
                    // it and closes; disconnecting can discard unread bytes.
                    let mut rest = [0];
                    let result =
                        tokio::time::timeout(Duration::from_secs(3), server.read(&mut rest))
                            .await
                            .unwrap();
                    assert!(matches!(result, Ok(0)) || result.is_err());
                }
                drop(server);
            };
            let (result, ()) = tokio::join!(transaction, service);
            if reply {
                assert_eq!(result.unwrap(), b"{}");
            } else if handshake {
                assert!(
                    matches!(result, Err(ServiceError::Rejected(_))),
                    "{result:?}"
                );
            } else {
                assert!(
                    matches!(result, Err(ServiceError::Protocol(_))),
                    "{result:?}"
                );
            }
        }
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn native_pipe_deadlines_close_stalled_reads_and_writes() {
        use tokio::net::windows::named_pipe::ServerOptions;
        for case in 0..3 {
            let endpoint = format!(r"\\.\pipe\ppvpn-deadline-test-{}", uuid::Uuid::new_v4());
            let mut server = ServerOptions::new()
                .first_pipe_instance(true)
                .in_buffer_size(64)
                .create(&endpoint)
                .unwrap();
            let body = if case == 2 {
                vec![0; 1024 * 1024]
            } else {
                b"{}".to_vec()
            };
            let transaction = transact(&endpoint, &body, Duration::ZERO, false);
            let service = async {
                server.connect().await.unwrap();
                if case != 2 {
                    request(&mut server).await;
                    if case == 1 {
                        server.write_all(&[0, 0, 0, 4, 1, 2]).await.unwrap();
                    }
                    let mut rest = [0];
                    let result =
                        tokio::time::timeout(Duration::from_secs(3), server.read(&mut rest))
                            .await
                            .expect("native pipe did not close");
                    assert!(matches!(result, Ok(0)) || result.is_err());
                } else {
                    tokio::time::sleep(Duration::from_millis(1500)).await;
                    let mut rest = Vec::new();
                    let _ =
                        tokio::time::timeout(Duration::from_secs(2), server.read_to_end(&mut rest))
                            .await
                            .expect("blocked write kept the native pipe open");
                    assert!(rest.len() < body.len() + 4);
                }
            };
            let (result, ()) = tokio::join!(transaction, service);
            assert_timeout(result);
        }
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn pipe_owner_verification_rejects_untrusted_owner_sids() {
        use std::os::windows::io::AsRawHandle;
        use tokio::net::windows::named_pipe::{ClientOptions, ServerOptions};
        use windows_sys::Win32::Foundation::LocalFree;
        use windows_sys::Win32::Security::Authorization::{GetSecurityInfo, SE_KERNEL_OBJECT};
        use windows_sys::Win32::Security::{
            WinNetworkServiceSid, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
        };

        let endpoint = format!(r"\\.\pipe\ppvpn-owner-test-{}", uuid::Uuid::new_v4());
        let _server = ServerOptions::new()
            .first_pipe_instance(true)
            .create(&endpoint)
            .unwrap();
        let client = ClientOptions::new().open(&endpoint).unwrap();

        // Kernel owner SID is readable on a client pipe handle.
        let mut owner: PSID = std::ptr::null_mut();
        let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        let status = unsafe {
            GetSecurityInfo(
                client.as_raw_handle() as _,
                SE_KERNEL_OBJECT,
                OWNER_SECURITY_INFORMATION,
                &mut owner,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut sd,
            )
        };
        if !sd.is_null() {
            unsafe { LocalFree(sd) };
        }
        assert_eq!(status, 0);
        assert!(!owner.is_null());

        // A pipe whose owner does not match the allowed SID list is rejected immediately.
        let rejected =
            super::super::verify_pipe_owner_sids(client.as_raw_handle(), &[WinNetworkServiceSid]);
        assert!(
            matches!(rejected, Err(ServiceError::Rejected(ref detail)) if detail.starts_with("SERVICE_PIPE_UNTRUSTED_OWNER:")),
            "{rejected:?}"
        );

        // An invalid / closed handle fails closed instead of allowing the pipe.
        let invalid: windows_sys::Win32::Foundation::HANDLE = std::ptr::null_mut();
        let bad = super::super::verify_pipe_owner_sids(
            invalid as std::os::windows::io::RawHandle,
            &[WinNetworkServiceSid],
        );
        assert!(matches!(bad, Err(ServiceError::Rejected(_))), "{bad:?}");
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn uac_restricted_non_admin_token_allows_client_io_and_denies_generic_write_and_hijack() {
        use std::ffi::OsStr;
        use std::io::{Read, Write};
        use std::os::windows::ffi::OsStrExt;
        use std::os::windows::fs::OpenOptionsExt;
        use std::os::windows::io::{AsRawHandle, FromRawHandle, IntoRawHandle, OwnedHandle};
        use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeServer};
        use windows_sys::Win32::Foundation::{
            CloseHandle, GetLastError, LocalFree, ERROR_ACCESS_DENIED, ERROR_SUCCESS, GENERIC_ALL,
            HANDLE, INVALID_HANDLE_VALUE,
        };
        use windows_sys::Win32::Security::Authorization::{
            GetSecurityInfo, SetEntriesInAclW, EXPLICIT_ACCESS_W, SET_ACCESS, SE_KERNEL_OBJECT,
            TRUSTEE_IS_SID, TRUSTEE_IS_WELL_KNOWN_GROUP, TRUSTEE_W,
        };
        use windows_sys::Win32::Security::{
            CheckTokenMembership, CreateRestrictedToken, CreateWellKnownSid,
            ImpersonateLoggedOnUser, InitializeSecurityDescriptor, RevertToSelf,
            SetSecurityDescriptorControl, SetSecurityDescriptorDacl, SetSecurityDescriptorOwner,
            WinAuthenticatedUserSid, WinBuiltinAdministratorsSid, WinLocalSystemSid, ACL,
            DISABLE_MAX_PRIVILEGE, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
            SECURITY_ATTRIBUTES, SECURITY_DESCRIPTOR, SE_DACL_PROTECTED, SID_AND_ATTRIBUTES,
            TOKEN_DUPLICATE, TOKEN_QUERY, WELL_KNOWN_SID_TYPE,
        };
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, FILE_READ_ATTRIBUTES,
            FILE_READ_DATA, FILE_READ_EA, FILE_WRITE_ATTRIBUTES, FILE_WRITE_DATA, FILE_WRITE_EA,
            PIPE_ACCESS_DUPLEX, READ_CONTROL, SYNCHRONIZE, WRITE_DAC, WRITE_OWNER,
        };
        use windows_sys::Win32::System::Pipes::{
            CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE,
            PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
        };
        use windows_sys::Win32::System::SystemServices::SECURITY_DESCRIPTOR_REVISION;
        use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

        const LEGACY_0_7_8_PIPE_CLIENT_ACCESS: u32 =
            FILE_READ_DATA | FILE_WRITE_DATA | FILE_READ_ATTRIBUTES | SYNCHRONIZE;

        // Mirrors `crates/service/src/ipc.rs::PIPE_CLIENT_ACCESS` (`0x0004` excluded).
        const SERVICE_PIPE_CLIENT_ACCESS: u32 = FILE_READ_DATA
            | FILE_WRITE_DATA
            | FILE_READ_EA
            | FILE_WRITE_EA
            | FILE_READ_ATTRIBUTES
            | FILE_WRITE_ATTRIBUTES
            | READ_CONTROL
            | SYNCHRONIZE;

        fn well_known_sid(kind: WELL_KNOWN_SID_TYPE) -> [u64; 10] {
            let mut buf = [0u64; 10];
            let mut size = std::mem::size_of_val(&buf) as u32;
            let ok = unsafe {
                CreateWellKnownSid(
                    kind,
                    std::ptr::null_mut(),
                    buf.as_mut_ptr().cast(),
                    &mut size,
                )
            };
            assert_ne!(ok, 0);
            buf
        }

        fn create_protected_server_pipe(
            endpoint: &str,
            first_instance: bool,
            client_access: u32,
            prefer_admin_owner: bool,
        ) -> (NamedPipeServer, bool) {
            struct AclGuard(*mut ACL);
            impl Drop for AclGuard {
                fn drop(&mut self) {
                    if !self.0.is_null() {
                        unsafe {
                            LocalFree(self.0.cast());
                        }
                    }
                }
            }

            let mut system_sid = well_known_sid(WinLocalSystemSid);
            let mut admins_sid = well_known_sid(WinBuiltinAdministratorsSid);
            let mut auth_users_sid = well_known_sid(WinAuthenticatedUserSid);

            let entry = |sid: PSID, permissions: u32| EXPLICIT_ACCESS_W {
                grfAccessPermissions: permissions,
                grfAccessMode: SET_ACCESS,
                grfInheritance: 0,
                Trustee: TRUSTEE_W {
                    pMultipleTrustee: std::ptr::null_mut(),
                    MultipleTrusteeOperation: 0,
                    TrusteeForm: TRUSTEE_IS_SID,
                    TrusteeType: TRUSTEE_IS_WELL_KNOWN_GROUP,
                    ptstrName: sid.cast(),
                },
            };
            let entries = [
                entry(system_sid.as_mut_ptr().cast(), GENERIC_ALL),
                entry(admins_sid.as_mut_ptr().cast(), GENERIC_ALL),
                entry(auth_users_sid.as_mut_ptr().cast(), client_access),
            ];

            unsafe {
                let mut acl: *mut ACL = std::ptr::null_mut();
                assert_eq!(
                    SetEntriesInAclW(
                        entries.len() as u32,
                        entries.as_ptr(),
                        std::ptr::null(),
                        &mut acl,
                    ),
                    ERROR_SUCCESS
                );
                let acl = AclGuard(acl);
                let wide: Vec<u16> = OsStr::new(endpoint)
                    .encode_wide()
                    .chain(std::iter::once(0))
                    .collect();
                let open_mode = PIPE_ACCESS_DUPLEX
                    | FILE_FLAG_OVERLAPPED
                    | if first_instance {
                        FILE_FLAG_FIRST_PIPE_INSTANCE
                    } else {
                        0
                    };

                for assign_admin_owner in [prefer_admin_owner, false] {
                    let mut sd: SECURITY_DESCRIPTOR = std::mem::zeroed();
                    assert_ne!(
                        InitializeSecurityDescriptor(
                            (&mut sd as *mut SECURITY_DESCRIPTOR).cast(),
                            SECURITY_DESCRIPTOR_REVISION,
                        ),
                        0
                    );
                    assert_ne!(
                        SetSecurityDescriptorDacl(
                            (&mut sd as *mut SECURITY_DESCRIPTOR).cast(),
                            1,
                            acl.0,
                            0,
                        ),
                        0
                    );
                    assert_ne!(
                        SetSecurityDescriptorControl(
                            (&mut sd as *mut SECURITY_DESCRIPTOR).cast(),
                            SE_DACL_PROTECTED,
                            SE_DACL_PROTECTED,
                        ),
                        0
                    );
                    if assign_admin_owner {
                        assert_ne!(
                            SetSecurityDescriptorOwner(
                                (&mut sd as *mut SECURITY_DESCRIPTOR).cast(),
                                admins_sid.as_mut_ptr().cast(),
                                0,
                            ),
                            0
                        );
                    }
                    let sa = SECURITY_ATTRIBUTES {
                        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                        lpSecurityDescriptor: (&mut sd as *mut SECURITY_DESCRIPTOR).cast(),
                        bInheritHandle: 0,
                    };
                    let raw = CreateNamedPipeW(
                        wide.as_ptr(),
                        open_mode,
                        PIPE_TYPE_BYTE
                            | PIPE_READMODE_BYTE
                            | PIPE_WAIT
                            | PIPE_REJECT_REMOTE_CLIENTS,
                        PIPE_UNLIMITED_INSTANCES,
                        4096,
                        4096,
                        0,
                        &sa,
                    );
                    if raw != INVALID_HANDLE_VALUE {
                        let owned = OwnedHandle::from_raw_handle(raw as _);
                        return (
                            NamedPipeServer::from_raw_handle(owned.into_raw_handle()).unwrap(),
                            assign_admin_owner,
                        );
                    }
                    if !assign_admin_owner {
                        panic!("CreateNamedPipeW failed: {}", GetLastError());
                    }
                }
                unreachable!()
            }
        }

        struct RawToken(HANDLE);
        unsafe impl Send for RawToken {}
        impl Drop for RawToken {
            fn drop(&mut self) {
                if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
                    unsafe {
                        CloseHandle(self.0);
                    }
                }
            }
        }

        struct RevertGuard;
        impl Drop for RevertGuard {
            fn drop(&mut self) {
                unsafe {
                    RevertToSelf();
                }
            }
        }

        let mut admins_sid = well_known_sid(WinBuiltinAdministratorsSid);
        let mut system_sid = well_known_sid(WinLocalSystemSid);
        let mut parent_is_admin = 0;
        unsafe {
            assert_ne!(
                CheckTokenMembership(
                    std::ptr::null_mut(),
                    admins_sid.as_mut_ptr().cast(),
                    &mut parent_is_admin,
                ),
                0
            );
        }

        let legacy_endpoint = format!(r"\\.\pipe\ppvpn-uac-078-test-{}", uuid::Uuid::new_v4());
        let (legacy_server, _) = create_protected_server_pipe(
            &legacy_endpoint,
            true,
            LEGACY_0_7_8_PIPE_CLIENT_ACCESS,
            parent_is_admin != 0,
        );

        let endpoint = format!(r"\\.\pipe\ppvpn-uac-client-test-{}", uuid::Uuid::new_v4());
        let (server1, owner_is_admins) = create_protected_server_pipe(
            &endpoint,
            true,
            SERVICE_PIPE_CLIENT_ACCESS,
            parent_is_admin != 0,
        );
        let (server2, _) = create_protected_server_pipe(
            &endpoint,
            false,
            SERVICE_PIPE_CLIENT_ACCESS,
            parent_is_admin != 0,
        );

        let restricted_token = unsafe {
            let mut process_token: HANDLE = std::ptr::null_mut();
            assert_ne!(
                OpenProcessToken(
                    GetCurrentProcess(),
                    TOKEN_DUPLICATE | TOKEN_QUERY,
                    &mut process_token,
                ),
                0
            );
            let process_token = RawToken(process_token);
            let disable = [
                SID_AND_ATTRIBUTES {
                    Sid: admins_sid.as_mut_ptr().cast(),
                    Attributes: 0,
                },
                SID_AND_ATTRIBUTES {
                    Sid: system_sid.as_mut_ptr().cast(),
                    Attributes: 0,
                },
            ];
            let mut restricted: HANDLE = std::ptr::null_mut();
            assert_ne!(
                CreateRestrictedToken(
                    process_token.0,
                    DISABLE_MAX_PRIVILEGE,
                    disable.len() as u32,
                    disable.as_ptr(),
                    0,
                    std::ptr::null(),
                    0,
                    std::ptr::null(),
                    &mut restricted,
                ),
                0
            );
            RawToken(restricted)
        };

        let serve_one = |mut server: NamedPipeServer| async move {
            server.connect().await.unwrap();
            request(&mut server).await;
            server.write_all(&[0, 0, 0, 2, b'{', b'}']).await.unwrap();
            let mut rest = [0u8; 1];
            let _ = tokio::time::timeout(Duration::from_secs(3), server.read(&mut rest)).await;
        };

        let endpoint_client = endpoint.clone();
        let legacy_endpoint_client = legacy_endpoint.clone();
        let client_thread = std::thread::spawn(move || {
            let token = restricted_token;
            let mut check_admins = well_known_sid(WinBuiltinAdministratorsSid);
            unsafe {
                assert_ne!(ImpersonateLoggedOnUser(token.0), 0);
            }
            let _revert = RevertGuard;

            let mut is_admin = 1;
            unsafe {
                assert_ne!(
                    CheckTokenMembership(
                        std::ptr::null_mut(),
                        check_admins.as_mut_ptr().cast(),
                        &mut is_admin,
                    ),
                    0
                );
            }
            assert_eq!(is_admin, 0, "impersonated UAC token must not be admin");

            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();

            // 1. Reproduce 0.7.8 UAC outage: both `GENERIC_READ | GENERIC_WRITE`
            //    openers fail with `ERROR_ACCESS_DENIED` (5) against the 0.7.8 DACL.
            let tokio_legacy = rt
                .block_on(async { ClientOptions::new().open(&legacy_endpoint_client) })
                .unwrap_err();
            assert_eq!(
                tokio_legacy.raw_os_error(),
                Some(ERROR_ACCESS_DENIED as i32)
            );
            let std_legacy = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&legacy_endpoint_client)
                .unwrap_err();
            assert_eq!(std_legacy.raw_os_error(), Some(ERROR_ACCESS_DENIED as i32));

            // 2. On the fixed 0.7.9 DACL, non-admin secondary pipe instance
            //    creation (`FILE_CREATE_PIPE_INSTANCE`) and ACL/owner mutation
            //    remain denied with `ERROR_ACCESS_DENIED`.
            let wide: Vec<u16> = OsStr::new(&endpoint_client)
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();
            let hijack = unsafe {
                CreateNamedPipeW(
                    wide.as_ptr(),
                    PIPE_ACCESS_DUPLEX,
                    PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                    PIPE_UNLIMITED_INSTANCES,
                    4096,
                    4096,
                    0,
                    std::ptr::null(),
                )
            };
            assert_eq!(hijack, INVALID_HANDLE_VALUE);
            assert_eq!(unsafe { GetLastError() }, ERROR_ACCESS_DENIED);

            let write_owner = std::fs::OpenOptions::new()
                .access_mode(WRITE_OWNER)
                .open(&endpoint_client)
                .unwrap_err();
            assert_eq!(write_owner.raw_os_error(), Some(ERROR_ACCESS_DENIED as i32));
            if owner_is_admins {
                let write_dac = std::fs::OpenOptions::new()
                    .access_mode(WRITE_DAC)
                    .open(&endpoint_client)
                    .unwrap_err();
                assert_eq!(write_dac.raw_os_error(), Some(ERROR_ACCESS_DENIED as i32));
            }

            // 3a. Production async RPC path (`async_pipe::transact`) succeeds
            //     on this exact impersonated thread.
            let reply = rt
                .block_on(transact(
                    &endpoint_client,
                    b"{}",
                    Duration::from_secs(3),
                    false,
                ))
                .unwrap();
            assert_eq!(reply, b"{}");

            // 3b. Production sync watch opener (`service::open_pipe`) + owner
            //     SID read (`READ_CONTROL`) + bidirectional I/O succeeds.
            let mut sync_pipe = super::super::open_pipe(&endpoint_client).unwrap();
            let mut owner: PSID = std::ptr::null_mut();
            let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
            let status = unsafe {
                GetSecurityInfo(
                    sync_pipe.as_raw_handle() as _,
                    SE_KERNEL_OBJECT,
                    OWNER_SECURITY_INFORMATION,
                    &mut owner,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    &mut sd,
                )
            };
            if !sd.is_null() {
                unsafe { LocalFree(sd) };
            }
            assert_eq!(status, ERROR_SUCCESS);
            assert!(!owner.is_null());
            if owner_is_admins {
                super::super::verify_pipe_owner_sids(
                    sync_pipe.as_raw_handle(),
                    &[WinLocalSystemSid, WinBuiltinAdministratorsSid],
                )
                .unwrap();
            }
            sync_pipe.write_all(&[0, 0, 0, 2, b'{', b'}']).unwrap();
            let mut echoed = [0u8; 6];
            sync_pipe.read_exact(&mut echoed).unwrap();
            assert_eq!(echoed, [0, 0, 0, 2, b'{', b'}']);
        });

        let ((), (), joined) = tokio::join!(
            serve_one(server1),
            serve_one(server2),
            tokio::task::spawn_blocking(move || client_thread.join().unwrap()),
        );
        joined.unwrap();
        drop(legacy_server);
    }
}
