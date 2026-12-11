//! Descriptor checks shared by the real-contract test and invalid fixtures.
//! This is test code: runtime authorization remains the handlers' responsibility.

mod annotations;
mod shapes;

use std::collections::{BTreeMap, BTreeSet};

use protox::prost_reflect::{DescriptorPool, Kind, MessageDescriptor, MethodDescriptor, Value};

pub type Methods = BTreeMap<(String, String), MethodDescriptor>;

pub fn check(pool: &DescriptorPool) -> Vec<String> {
    let mut checks = Checks {
        pool,
        methods: pool
            .services()
            .filter(|service| service.package_name() == "atomic")
            .flat_map(|service| {
                service
                    .methods()
                    .map(|method| {
                        (
                            (service.name().to_owned(), method.name().to_owned()),
                            method,
                        )
                    })
                    .collect::<Vec<_>>()
            })
            .collect(),
        failures: Vec::new(),
    };
    checks.require(!checks.methods.is_empty(), "contract has no Atomic RPCs");
    annotations::check(&mut checks);
    shapes::check(&mut checks);
    checks.failures
}

struct Checks<'a> {
    pool: &'a DescriptorPool,
    methods: Methods,
    failures: Vec<String>,
}

impl Checks<'_> {
    fn require(&mut self, condition: bool, description: impl Into<String>) {
        if !condition {
            self.failures.push(description.into());
        }
    }

    fn method(&mut self, service: &str, name: &str) -> Option<MethodDescriptor> {
        let method = self.methods.get(&(service.into(), name.into())).cloned();
        self.require(
            method.is_some(),
            format!("{service}.{name}: missing reviewed method"),
        );
        method
    }

    fn message(&mut self, name: &str) -> Option<MessageDescriptor> {
        let message = self.pool.get_message_by_name(&format!("atomic.{name}"));
        self.require(message.is_some(), format!("{name}: missing message"));
        message
    }

    fn field(&mut self, message: &str, name: &str, kind: &str) {
        if let Some(message) = self.message(message) {
            self.require(
                message.get_field_by_name(name).is_some_and(|field| {
                    matches!(field.kind(), Kind::Message(target) if target.full_name() == format!("atomic.{kind}"))
                }),
                format!("{}.{name}: missing {kind}", message.name()),
            );
        }
    }

    fn named_field(&mut self, message: &str, name: &str) {
        if let Some(message) = self.message(message) {
            self.require(
                message.get_field_by_name(name).is_some(),
                format!("{}: missing {name}", message.name()),
            );
        }
    }

    fn enum_value(&mut self, enumeration: &str, name: &str, expected: i32) {
        let value = self
            .pool
            .get_enum_by_name(&format!("atomic.{enumeration}"))
            .and_then(|descriptor| descriptor.get_value_by_name(name));
        self.require(
            value.is_some_and(|value| value.number() == expected),
            format!("{enumeration}.{name}: expected {expected}"),
        );
    }
}

/// Read options through reflection: prost_types drops unknown extension fields.
#[derive(Default)]
struct Options {
    scope: i32,
    callers: BTreeSet<i32>,
    effects: BTreeSet<i32>,
    capabilities: BTreeSet<String>,
}

impl Options {
    fn of(method: &MethodDescriptor) -> Self {
        let mut options = Self::default();
        for (extension, value) in method.options().extensions() {
            match (extension.full_name(), value) {
                ("atomic.execution_scope", Value::EnumNumber(scope)) => options.scope = *scope,
                ("atomic.allowed_caller", Value::List(values)) => options.callers = enums(values),
                ("atomic.effect", Value::List(values)) => options.effects = enums(values),
                ("atomic.required_capability", Value::List(values)) => {
                    options.capabilities = values
                        .iter()
                        .filter_map(|value| {
                            if let Value::String(value) = value {
                                Some(value.clone())
                            } else {
                                None
                            }
                        })
                        .collect();
                }
                _ => {}
            }
        }
        options
    }
}

fn enums(values: &[Value]) -> BTreeSet<i32> {
    values
        .iter()
        .filter_map(|value| {
            if let Value::EnumNumber(value) = value {
                Some(*value)
            } else {
                None
            }
        })
        .collect()
}

fn has_message(message: &MessageDescriptor, kind: &str, number: Option<u32>) -> bool {
    message.fields().any(|field| {
        number.is_none_or(|number| field.number() == number)
            && matches!(field.kind(), Kind::Message(target) if target.full_name() == format!("atomic.{kind}"))
    })
}
