//! The `execute` tool's model-facing texts as opencode 2.7.0 has them, byte for byte (#75741, #75747, #76528,
//! #76531): the description for every `(full, repl, fetch)`, the `timeout` input's description, the catalog header
//! and the hint for a script that reads `inputs` without a block.
//!
//! `fixtures/execute-texts-2.7.0.json` was produced by evaluating the constants of
//! `packages/core/src/codemode/{tool,catalog}.ts` at v2.7.0 with bun; `{searchSignature}` stands for the `search`
//! signature, which comes from the interpreter package and did not change.

use oc_codemode::execute_tool::{self, description_for, format_timeout};
use serde_json::Value;

fn fixture() -> Value {
    serde_json::from_str(include_str!("fixtures/execute-texts-2.7.0.json")).unwrap()
}

#[test]
fn every_description_is_upstreams() {
    let fixture = fixture();
    let variants = fixture["description"].as_object().unwrap();
    assert_eq!(variants.len(), 8);
    for full in [false, true] {
        for repl in [false, true] {
            for fetch in [false, true] {
                let key = format!(
                    "{}-{}-{}",
                    if full { "full" } else { "plain" },
                    if repl { "repl" } else { "fresh" },
                    if fetch { "fetch" } else { "nofetch" }
                );
                assert_eq!(description_for(full, repl, fetch), variants[&key].as_str().unwrap(), "{key}");
            }
        }
    }
}

#[test]
fn the_timeout_input_and_its_format_are_upstreams() {
    let fixture = fixture();
    assert_eq!(execute_tool::full_input_schema()["properties"]["timeout"]["description"], fixture["timeoutDescription"]);
    for (ms, text) in fixture["formatTimeout"].as_object().unwrap() {
        assert_eq!(format_timeout(ms.parse().unwrap()), text.as_str().unwrap(), "{ms}");
    }
}

#[test]
fn the_catalog_header_and_the_inputs_hint_are_upstreams() {
    let fixture = fixture();
    let header = fixture["catalogHeader"].as_str().unwrap().replace("{searchSignature}", oc_codemode::tool_runtime::SEARCH_SIGNATURE);
    assert_eq!(oc_codemode::catalog::header(), header);
    assert_eq!(execute_tool::MISSING_INPUTS_HINT, fixture["missingInputsHint"].as_str().unwrap());
}
