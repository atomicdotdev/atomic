//! What the contract declares about a method, read from its descriptors.
//!
//! Every method of the contract declares where it runs, who may call it,
//! which capabilities it needs and what it may touch (the options of
//! `atomic/common/options.proto`). An endpoint advertises those declarations
//! in `GetCapabilities`; reading them from the embedded descriptor set keeps
//! what is advertised and what is declared from drifting apart.

use prost::Message;

use crate::atomic::MethodDescriptorInfo;

// The slice of `google/protobuf/descriptor.proto` that holds the method
// options, with the contract's extensions (51001..=51004) as fields: the
// stock descriptor types drop extensions on decode.
#[derive(Clone, PartialEq, Message)]
struct Set {
    #[prost(message, repeated, tag = "1")]
    file: Vec<File>,
}

#[derive(Clone, PartialEq, Message)]
struct File {
    #[prost(string, optional, tag = "2")]
    package: Option<String>,
    #[prost(message, repeated, tag = "6")]
    service: Vec<Service>,
}

#[derive(Clone, PartialEq, Message)]
struct Service {
    #[prost(string, optional, tag = "1")]
    name: Option<String>,
    #[prost(message, repeated, tag = "2")]
    method: Vec<Method>,
}

#[derive(Clone, PartialEq, Message)]
struct Method {
    #[prost(string, optional, tag = "1")]
    name: Option<String>,
    #[prost(message, optional, tag = "4")]
    options: Option<Options>,
}

#[derive(Clone, PartialEq, Message)]
struct Options {
    #[prost(int32, optional, tag = "51001")]
    execution_scope: Option<i32>,
    #[prost(string, repeated, tag = "51002")]
    required_capability: Vec<String>,
    #[prost(int32, repeated, tag = "51003")]
    allowed_caller: Vec<i32>,
    #[prost(int32, repeated, tag = "51004")]
    effect: Vec<i32>,
}

/// The contract's package.
const PACKAGE: &str = "atomic";

/// The contract's descriptors with their options intact (see `build.rs`).
const DECLARATIONS: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/atomic_declarations.bin"));

/// What the contract declares about every method of `service`, in the order
/// the service lists them. Empty when the contract has no such service.
pub fn declared_methods(service: &str) -> Vec<MethodDescriptorInfo> {
    let Ok(set) = Set::decode(DECLARATIONS) else {
        return Vec::new();
    };
    set.file
        .iter()
        .filter(|file| file.package.as_deref() == Some(PACKAGE))
        .flat_map(|file| &file.service)
        .filter(|declared| declared.name.as_deref() == Some(service))
        .flat_map(|declared| &declared.method)
        .filter_map(|method| {
            let options = method.options.clone().unwrap_or_default();
            Some(MethodDescriptorInfo {
                service: service.to_string(),
                method: method.name.clone()?,
                scope: options.execution_scope.unwrap_or_default(),
                required_capabilities: options.required_capability,
                allowed_callers: options.allowed_caller,
                effects: options.effect,
            })
        })
        .collect()
}

/// What the contract declares about one method.
pub fn declared(service: &str, method: &str) -> Option<MethodDescriptorInfo> {
    declared_methods(service)
        .into_iter()
        .find(|info| info.method == method)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::atomic::{CallerClass, ExecutionScope, RpcEffect};

    #[test]
    fn a_method_s_declarations_are_read_from_the_descriptors() {
        assert_eq!(
            declared("InsightsService", "GetUsageInsights"),
            Some(MethodDescriptorInfo {
                service: "InsightsService".into(),
                method: "GetUsageInsights".into(),
                scope: ExecutionScope::Both as i32,
                required_capabilities: vec!["knowledge.read".into()],
                allowed_callers: vec![
                    CallerClass::Local as i32,
                    CallerClass::RemoteIdentity as i32
                ],
                effects: vec![RpcEffect::RepositoryRead as i32],
            })
        );
        // The negotiation pair declares no capability: gating the handshake
        // on one would be circular.
        let health = declared("DaemonService", "Health").unwrap();
        assert!(health.required_capabilities.is_empty());
        assert_eq!(declared("InsightsService", "NoSuchMethod"), None);
        assert!(declared_methods("NoSuchService").is_empty());
    }

    #[test]
    fn every_insights_method_is_declared() {
        let declared = declared_methods("InsightsService");
        let names: Vec<&str> = declared.iter().map(|info| info.method.as_str()).collect();
        assert_eq!(names, crate::daemon::services_insights::METHODS);
        // Each one's declarations are read, not defaulted.
        for info in &declared {
            assert_eq!(info.scope, ExecutionScope::Both as i32, "{}", info.method);
            assert_eq!(
                info.required_capabilities,
                vec!["knowledge.read".to_string()]
            );
            assert_eq!(
                info.allowed_callers,
                vec![
                    CallerClass::Local as i32,
                    CallerClass::RemoteIdentity as i32
                ]
            );
            assert_eq!(info.effects, vec![RpcEffect::RepositoryRead as i32]);
        }
    }
}
