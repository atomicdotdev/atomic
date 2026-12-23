//! The trusted-local caller class at the service boundary.
//!
//! Signing with a host-local key — a record signed as the host's identity,
//! a revise signed as its author — is a privilege of an in-process caller.
//! Only an in-process dispatcher can stamp that context with [`request`]:
//! tonic never transmits extensions, so no network header can turn a
//! transport request into permission to use the host's keys. A request that
//! carries a restricted credential is never trusted-local, whatever else it
//! carries.

use tonic::Request;

use super::sandbox_grants::{SandboxGrant, SANDBOX_TOKEN_METADATA};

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
    // Transport hosts must also enforce the descriptor's LOCAL caller class.
    // Never treat restricted bearer/sandbox requests as trusted local signing.
    request.extensions().get::<TrustedLocal>().is_some()
        && !request.metadata().contains_key("authorization")
        && !request.metadata().contains_key(SANDBOX_TOKEN_METADATA)
        && request.extensions().get::<SandboxGrant>().is_none()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_unrestricted_in_process_request_is_trusted_local() {
        assert!(is_trusted_local(&request(())));
        assert!(
            !is_trusted_local(&Request::new(())),
            "no in-process context"
        );
        let mut bearer = request(());
        bearer
            .metadata_mut()
            .insert("authorization", "Bearer fixture".parse().unwrap());
        assert!(!is_trusted_local(&bearer), "a bearer credential");
        let mut sandbox = request(());
        sandbox.metadata_mut().insert_bin(
            SANDBOX_TOKEN_METADATA,
            tonic::metadata::MetadataValue::from_bytes(b"fixture"),
        );
        assert!(!is_trusted_local(&sandbox), "a sandbox token");
        let mut grant = request(());
        grant.extensions_mut().insert(SandboxGrant {
            repository_id: Vec::new(),
            view: String::new(),
            view_id: None,
            acting_as: None,
            capabilities: Default::default(),
            expires: chrono::Utc::now(),
        });
        assert!(!is_trusted_local(&grant), "a host-attached sandbox grant");
    }
}
