use std::collections::BTreeSet;

use ds5bridge_runtime::control::{CONTROL_METHODS, PROTOCOL_VERSION};
use serde_json::Value;

fn object(value: &Value) -> &serde_json::Map<String, Value> {
    value.as_object().expect("contract root must be an object")
}

#[test]
fn control_contract_matches_the_runtime_protocol() {
    let contract: Value =
        serde_json::from_str(include_str!("../../../contracts/control-api.v1.json"))
            .expect("control contract must be valid JSON");
    let root = object(&contract);
    assert_eq!(
        root["protocol_version"].as_u64(),
        Some(u64::from(PROTOCOL_VERSION))
    );

    let contract_methods = root["methods"]
        .as_array()
        .expect("methods must be an array");
    let methods: BTreeSet<_> = contract_methods
        .iter()
        .map(|method| {
            method["name"]
                .as_str()
                .expect("method name must be a string")
        })
        .collect();
    assert_eq!(
        methods.len(),
        contract_methods.len(),
        "control contract contains duplicate method names"
    );
    let implemented: BTreeSet<_> = CONTROL_METHODS.into_iter().collect();
    assert_eq!(methods, implemented);
}

#[test]
fn feature_controls_reference_only_public_methods() {
    let contract: Value = serde_json::from_str(include_str!("../../../contracts/features.v1.json"))
        .expect("feature contract must be valid JSON");
    let methods: BTreeSet<_> = CONTROL_METHODS.into_iter().collect();
    let mut feature_ids = BTreeSet::new();

    for feature in contract["features"]
        .as_array()
        .expect("features must be an array")
    {
        let id = feature["id"].as_str().expect("feature id must be a string");
        assert!(feature_ids.insert(id), "duplicate feature id {id}");
        if let Some(controls) = feature.get("controls") {
            for control in controls
                .as_array()
                .expect("feature controls must be an array")
            {
                let control = control.as_str().expect("feature control must be a string");
                assert!(
                    methods.contains(control),
                    "feature {id} references unknown method {control}"
                );
            }
        }
    }
}

#[test]
fn kernel_contract_keeps_module_delivery_downstream() {
    let contract: Value = serde_json::from_str(include_str!(
        "../../../contracts/kernel-requirements.v1.json"
    ))
    .expect("kernel contract must be valid JSON");
    let delivery = &contract["module_delivery"];
    assert_eq!(delivery["owner"], "downstream system integration");
    assert_eq!(
        delivery["required_modules"],
        serde_json::json!(["ds5bridge_vhci", "ds5bridge_gadget"])
    );
}
