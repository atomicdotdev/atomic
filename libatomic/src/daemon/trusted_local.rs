//! The trusted-local caller class at the service boundary.
//!
//! Signing with a host-local key — a record signed as the host's identity, a
//! revise signed as its author — is for the host's own callers only:
//!
//! * a request an in-process dispatcher stamped with [`request`]: the CLI's
//!   default local service mode, and `LocalService`;
//! * a request the daemon's transport accepted on its Unix-domain socket,
//!   which is how reactor mode reaches the same handlers. tonic's server
//!   attaches the accepted connection's own identity to every request it
//!   serves; a client can neither send nor alter it, and a network transport
//!   carries a different type. The socket is the daemon's own, in a private
//!   per-user runtime directory, so a process that can connect to it is
//!   already one the daemon acts for.
//!
//! A request that carries a bearer or sandbox credential is never
//! trusted-local, however it arrived. [`is_trusted_local`] is the one place
//! that decides.

use tonic::Request;

use super::sandbox_grants::{SandboxGrant, SANDBOX_TOKEN_METADATA};

#[cfg(unix)]
use tonic::transport::server::UdsConnectInfo;

/// Marks a request an in-process dispatcher built for a trusted local caller.
#[derive(Clone, Copy)]
struct TrustedLocal;

/// Wrap a request for a trusted in-process caller.
pub fn request<T>(input: T) -> Request<T> {
    let mut request = Request::new(input);
    request.extensions_mut().insert(TrustedLocal);
    request
}

/// Whether a request may use host-local signing keys.
pub fn is_trusted_local<T>(request: &Request<T>) -> bool {
    // Never treat restricted bearer/sandbox requests as trusted local signing.
    (request.extensions().get::<TrustedLocal>().is_some() || accepted_on_local_socket(request))
        && !request.metadata().contains_key("authorization")
        && !request.metadata().contains_key(SANDBOX_TOKEN_METADATA)
        && request.extensions().get::<SandboxGrant>().is_none()
}

/// Whether the daemon's transport accepted this request on a Unix-domain
/// socket: the connection's own identity, which tonic's server attaches to
/// every request it serves and no client can supply.
fn accepted_on_local_socket<T>(request: &Request<T>) -> bool {
    #[cfg(unix)]
    {
        request.extensions().get::<UdsConnectInfo>().is_some()
    }
    #[cfg(not(unix))]
    {
        let _ = request;
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_credential(request: &mut Request<()>, bearer: bool) {
        if bearer {
            request
                .metadata_mut()
                .insert("authorization", "Bearer fixture".parse().unwrap());
        } else {
            request.metadata_mut().insert_bin(
                SANDBOX_TOKEN_METADATA,
                tonic::metadata::MetadataValue::from_bytes(b"fixture"),
            );
        }
    }

    #[test]
    fn only_the_hosts_own_uncredentialed_caller_is_trusted_local() {
        assert!(is_trusted_local(&request(())), "an in-process request");
        assert!(
            !is_trusted_local(&Request::new(())),
            "neither in-process nor on the daemon's socket"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_request_the_daemon_accepted_on_its_socket_is_a_local_caller() {
        // What tonic's server attaches to a request served over a Unix socket.
        let mut socket = Request::new(());
        socket.extensions_mut().insert(UdsConnectInfo {
            peer_addr: None,
            peer_cred: None,
        });
        assert!(is_trusted_local(&socket));
    }

    #[test]
    fn a_credential_is_never_trusted_local_however_the_request_arrived() {
        for bearer in [true, false] {
            let mut request = request(());
            with_credential(&mut request, bearer);
            assert!(!is_trusted_local(&request), "in process, bearer: {bearer}");
        }
        let mut grant = request(());
        grant.extensions_mut().insert(SandboxGrant {
            repository_id: Vec::new(),
            view: String::new(),
            view_id: None,
            acting_as: None,
            capabilities: Default::default(),
            expires: chrono::Utc::now(),
        });
        assert!(!is_trusted_local(&grant), "a sandbox grant");

        #[cfg(unix)]
        for (stamped, bearer) in [(true, true), (true, false), (false, true), (false, false)] {
            let mut request = if stamped {
                request(())
            } else {
                Request::new(())
            };
            request.extensions_mut().insert(UdsConnectInfo {
                peer_addr: None,
                peer_cred: None,
            });
            with_credential(&mut request, bearer);
            assert!(
                !is_trusted_local(&request),
                "on the daemon's socket, stamped: {stamped}, bearer: {bearer}"
            );
        }
    }
}
