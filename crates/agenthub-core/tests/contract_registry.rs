use agenthub_core::services::{
    commands,
    dispatch::SHARED_COMMANDS,
    system::{Capability, HostSurface},
};
use serde_json::Value;
use std::collections::BTreeSet;

fn read(name: &str) -> Value {
    let path = format!("{}/../../contracts/{name}", env!("CARGO_MANIFEST_DIR"));
    serde_json::from_slice(&std::fs::read(&path).unwrap_or_else(|err| panic!("{path}: {err}")))
        .unwrap_or_else(|err| panic!("{path}: {err}"))
}

fn contract() -> Value {
    read("agenthub-contract.json")
}

fn actions(contract: &Value) -> &[Value] {
    contract["actions"].as_array().unwrap()
}

fn strings(value: &Value) -> BTreeSet<&str> {
    value
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item.as_str().unwrap())
        .collect()
}

/// Ids of the actions whose `key` is `handler`, or anything at all when `handler` is `None`.
fn handled<'a>(contract: &'a Value, key: &str, handler: Option<&str>) -> BTreeSet<&'a str> {
    actions(contract)
        .iter()
        .filter(|action| {
            action[key]
                .as_str()
                .is_some_and(|value| handler.is_none_or(|expected| value == expected))
        })
        .map(|action| action["id"].as_str().unwrap())
        .collect()
}

#[test]
fn contract_schema_locks_the_registry_shape() {
    let schema = read("agenthub-contract.schema.json");
    let keys = |value: &Value| -> BTreeSet<String> {
        value.as_object().unwrap().keys().cloned().collect()
    };
    assert_eq!(schema["additionalProperties"], false);
    assert_eq!(keys(&schema["properties"]), keys(&contract()));
    assert_eq!(
        strings(&schema["required"]),
        keys(&contract()).iter().map(String::as_str).collect()
    );
    let action = &schema["$defs"]["action"];
    assert_eq!(action["additionalProperties"], false);
    assert_eq!(strings(&action["required"]), ["id", "scope"].into());
}

#[test]
fn contract_registry_matches_core_host_surfaces_and_capabilities() {
    let contract = contract();
    assert_eq!(
        strings(&contract["hostSurfaces"]),
        HostSurface::ALL.iter().map(|s| s.as_str()).collect()
    );
    assert_eq!(
        strings(&contract["capabilities"]),
        Capability::all().iter().map(|c| c.as_str()).collect()
    );
    let matrix = contract["capabilitiesByHostSurface"].as_object().unwrap();
    assert_eq!(matrix.len(), HostSurface::ALL.len());
    for &surface in HostSurface::ALL {
        assert_eq!(
            strings(&matrix[surface.as_str()]),
            Capability::all()
                .iter()
                .filter(|capability| capability.is_supported_on_surface(surface))
                .map(|capability| capability.as_str())
                .collect(),
            "contract capability matrix drifted for {}",
            surface.as_str()
        );
    }
}

/// The hosts check the other half: that each answers exactly the actions registered for it.
#[test]
fn contract_registry_names_the_rpc_allowlist_and_the_shared_table() {
    let contract = contract();
    let shared = SHARED_COMMANDS.iter().copied().collect::<BTreeSet<_>>();
    assert_eq!(
        handled(&contract, "linuxRpc", None),
        commands::ALLOWED_RPC_COMMANDS.iter().copied().collect()
    );
    assert_eq!(handled(&contract, "linuxRpc", Some("core")), shared);
    assert_eq!(handled(&contract, "ffiHandler", Some("core")), shared);
}

#[test]
fn actions_declare_their_hosts_and_payloads() {
    let contract = contract();
    let catalog = strings(&contract["dtoCatalog"]);
    assert_eq!(
        contract["dtoCatalog"].as_array().unwrap(),
        &catalog
            .iter()
            .map(|name| Value::from(*name))
            .collect::<Vec<_>>(),
        "dtoCatalog must be sorted and unique"
    );
    let mut ids = BTreeSet::new();
    for action in actions(&contract) {
        let id = action["id"].as_str().unwrap();
        assert!(ids.insert(id), "action {id} is registered twice");
        let hosts = [&action["linuxRpc"], &action["ffiHandler"]]
            .iter()
            .filter(|handler| handler.is_string())
            .count();
        match action["scope"].as_str().unwrap() {
            "shared" => assert_eq!(hosts, 2, "shared action {id} must name both hosts"),
            "host_only" => {
                assert_eq!(hosts, 1, "host-only action {id} must name one host");
                assert!(
                    action["hostOnlyReason"]
                        .as_str()
                        .is_some_and(|reason| !reason.trim().is_empty()),
                    "host-only action {id} must declare hostOnlyReason"
                );
            }
            other => panic!("unsupported action scope {other} for {id}"),
        }
        if action["ffiHandler"].is_string() {
            for key in ["requestDto", "responseDto"] {
                let dto = action[key]
                    .as_str()
                    .unwrap_or_else(|| panic!("action {id} must declare {key}"));
                assert!(catalog.contains(dto), "action {id} names unknown DTO {dto}");
            }
        }
    }
}
