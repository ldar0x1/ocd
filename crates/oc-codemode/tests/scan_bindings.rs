//! `CodeMode.scanTools` and execution bindings (`packages/codemode/test/scan.test.ts`, 2.2.5).

mod common;

use std::sync::Arc;

use oc_codemode::codemode::{CodeMode, ExecResult, ExecutionLimits};
use oc_codemode::host::NoTools;
use serde_json::json;

fn runtime(bindings: Vec<(&str, serde_json::Value)>) -> CodeMode {
    CodeMode::new(Vec::new(), Arc::new(NoTools), Vec::new(), ExecutionLimits::default())
        .unwrap()
        .with_bindings(bindings.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
}

#[tokio::test]
async fn binds_outer_globals_that_programs_can_read_or_shadow() {
    let read = runtime(vec![("state", json!({"count": 4})), ("runs", json!(2)), ("input", json!({"state": {"count": 4}}))])
        .execute("return { prev: state.count, runs, same: input.state.count }")
        .await;
    match read {
        ExecResult::Success { value, .. } => assert_eq!(value, json!({"prev": 4, "runs": 2, "same": 4})),
        other => panic!("{other:?}"),
    }
    let shadowed = runtime(vec![("state", json!({"count": 4}))]).execute("const state = 9\nreturn { wake: true, state }").await;
    match shadowed {
        ExecResult::Success { value, .. } => assert_eq!(value, json!({"wake": true, "state": 9})),
        other => panic!("{other:?}"),
    }
}

/// Every case of `fixtures/scan_tools.jsonl` (captured from upstream 2.3.1's `CodeMode.scanTools`, re-recorded on
/// 2.4.1, where an import's bindings shadow `tools`, on 2.4.5, whose diagnostics end in a stack line, and on 2.6.4,
/// which parses TypeScript and names the token with a code frame; see `tests/recorder/scan-cases.ts`) gives the same
/// paths or diagnostic, class bodies included.
#[test]
fn scan_tools_matches_upstream() {
    for line in include_str!("fixtures/scan_tools.jsonl").lines() {
        let case: serde_json::Value = serde_json::from_str(line).unwrap();
        let code = case["code"].as_str().unwrap();
        let got = match oc_codemode::scan::scan_tools(code) {
            Ok(paths) => json!({"_id": "Result", "_tag": "Success", "value": paths}),
            Err(d) => json!({"_id": "Result", "_tag": "Failure", "failure": serde_json::to_value(&d).unwrap()}),
        };
        assert!(common::json_eq_strict(&got, &case["result"]), "{code}\n  got      {got}\n  expected {}", case["result"]);
    }
}

#[test]
fn scan_tools_results() {
    use oc_codemode::scan::scan_tools;
    assert_eq!(scan_tools("return await tools.a.b({}) && tools.c({})").unwrap(), vec!["a.b", "c"]);
    assert!(scan_tools("return tools").is_err());
    assert!(scan_tools("var tools = 1; return tools").unwrap().is_empty());
}

// scan.test.ts (2.6.4) "reads programs with type annotations": the scan parses TypeScript, as programs run.
#[test]
fn scan_tools_reads_type_annotations() {
    use oc_codemode::scan::scan_tools;
    let scanned = scan_tools("const read = (path: string) => tools.files.read({ path })\nreturn read(\"a\" as string)");
    assert_eq!(scanned.unwrap(), vec!["files.read"]);
}

/// `fixtures/scan_program.jsonl`: 2.4.1's `CodeMode.scanProgram(code, ["fetch", "Bun"], ["slice"])`, which automations
/// read to authorize `fetch` and Bun's file APIs (#65236). 2.4.5 and 2.6.4 (parsing TypeScript) give the same
/// results.
#[test]
fn scan_program_matches_upstream() {
    for line in include_str!("fixtures/scan_program.jsonl").lines() {
        let case: serde_json::Value = serde_json::from_str(line).unwrap();
        let code = case["code"].as_str().unwrap();
        let got = match oc_codemode::scan::scan_program(code, &["fetch", "Bun"], &["slice"]) {
            Err(d) => json!({ "failure": d.message }),
            Ok(scanned) => json!({
                "tools": scanned.tools,
                "globals": scanned
                    .globals
                    .iter()
                    .map(|(name, uses)| json!([name, uses.iter().map(|u| json!({ "member": u.member, "resultMembers": u.result_members })).collect::<Vec<_>>()]))
                    .collect::<Vec<_>>(),
                "modules": scanned.modules,
            }),
        };
        assert_eq!(got, case["result"], "{code}");
    }
}

// scan.test.ts (2.5.1, #68619) "ignores tools shadowed by a block-scoped loop variable".
#[test]
fn ignores_tools_shadowed_by_a_loop_variable() {
    for code in [
        "for (const tools of [[]]) tools[dynamicKey]()\nreturn []",
        "for (const tools in {}) tools[dynamicKey]()\nreturn []",
        "for (let tools = 0; tools < 1; tools += 1) { tools[dynamicKey]() }\nreturn []",
    ] {
        assert_eq!(oc_codemode::scan::scan_tools(code).map_err(|d| d.message), Ok(Vec::<String>::new()), "{code}");
    }
}

// scan.test.ts (2.7.0, #74426) "ignores tools shadowed inside a switch or a class static block": the cases of a
// switch share one scope, which its discriminant is outside of, and a static block keeps its `var`s.
#[test]
fn ignores_tools_shadowed_inside_a_switch_or_a_class_static_block() {
    use oc_codemode::scan::scan_tools;
    for code in [
        "switch (1) { case 1: const tools = { a: { b() {} } }; tools.a.b() }\nreturn []",
        "switch (1) { case 0: let tools = { a: { b() {} } }; break; default: tools.a.b() }\nreturn []",
        "class C { static { const tools = { a: { b() {} } }; tools.a.b() } }\nreturn []",
        "class C { static { if (true) { var tools = { a: { b() {} } } } tools.a.b() } }\nreturn []",
    ] {
        assert_eq!(scan_tools(code).map_err(|d| d.message), Ok(Vec::<String>::new()), "{code}");
    }
    assert_eq!(
        scan_tools(
            "switch (1) { case 1: { const tools = 1 } await tools.slack.post({}) }\nclass C { static { var tools = 1 } }\nreturn await tools.files.read({})"
        )
        .map_err(|d| d.message),
        Ok(vec!["slack.post".to_string(), "files.read".to_string()])
    );
    assert_eq!(
        scan_tools("switch (await tools.files.delete({})) { case 1: const tools = 1 }\nreturn 1").map_err(|d| d.message),
        Ok(vec!["files.delete".to_string()])
    );
}
