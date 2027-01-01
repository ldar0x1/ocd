//! opencode 2.7.0's catalog (#77052, #77087, #75357): the package a model takes by its type, free and unpriced
//! models, the tool-list changes a route can apply, the config's provider and model overlay in two passes, and the
//! catalog the 2.7.0 binary embeds.
//!
//! Upstream has no test file for `Model.resolveTypeDefault` or for the overlay's two passes (its own coverage is
//! `models.test.ts`, `catalog.test.ts`, `model-free.test.ts`, `provider-opencode.test.ts`, whose ports are in
//! `catalog_models_dev.rs` and `catalog_2_1.rs`); the cases here are read off `packages/core/src/model.ts` and
//! `packages/core/src/config/plugin/provider.ts`. `packages/ai/test/catalog.test.ts` and `cost.test.ts` test the
//! `@opencode/ai` library's own per-provider catalog and cost estimate, which ocd doesn't have: the bundled catalog's
//! checks below stand where the first would.

use oc_ai::catalog::config::ConfigProviders;
use oc_ai::catalog::models_dev::bundled;
use oc_ai::catalog::packages::{compare_package, most_common, package_kind};
use oc_ai::catalog::registry::{
    effective_model_with, is_free, resolve_type_default, Access, Catalog, CatalogPlugin, ModelEditor, ProviderEditor, TypeDefault,
};
use oc_ai::catalog::types::{Cost, CostCache, ModelInfo, ProviderInfo, CATALOG_PACKAGES};
use oc_ai::json::Object;
use serde_json::{json, Value};
use std::cmp::Ordering;

const COMPATIBLE: &str = "@opencode/ai/providers/openai-compatible";

struct Fold<P: FnMut(&mut ProviderEditor), M: FnMut(&mut ModelEditor<'_>)> {
    p: P,
    m: M,
}

impl<P: FnMut(&mut ProviderEditor), M: FnMut(&mut ModelEditor<'_>)> CatalogPlugin for Fold<P, M> {
    fn providers(&mut self, editor: &mut ProviderEditor) {
        (self.p)(editor)
    }
    fn models(&mut self, editor: &mut ModelEditor<'_>) {
        (self.m)(editor)
    }
}

fn providers<'a>(p: impl FnMut(&mut ProviderEditor) + 'a) -> Box<dyn CatalogPlugin + 'a> {
    Box::new(Fold { p, m: |_: &mut ModelEditor<'_>| {} })
}

fn build(mut plugins: Vec<Box<dyn CatalogPlugin + '_>>) -> Catalog {
    Catalog::build(&mut plugins, &Access::new())
}

fn obj(value: Value) -> Object {
    value.as_object().unwrap().clone()
}

fn provider(id: &str, package: &str) -> ProviderInfo {
    let mut info = ProviderInfo::empty(id);
    info.package = package.into();
    info
}

/// A model of `kind` on `package` (none when empty), with a base URL of its own when one is given.
fn typed(id: &str, kind: &str, package: &str, url: Option<&str>) -> ModelInfo {
    let mut m = ModelInfo::default_for("acme", id);
    m.kind = Some(kind.into());
    m.package = (!package.is_empty()).then(|| package.to_string());
    m.settings = url.map(|u| obj(json!({"baseURL": u})));
    m
}

fn default_of(package: Option<&str>, base_url: Option<&str>) -> TypeDefault {
    TypeDefault { package: package.map(str::to_string), base_url: base_url.map(str::to_string) }
}

fn cost(input: f64, output: f64) -> Vec<Cost> {
    vec![Cost { tier: None, input, output, cache: CostCache::default() }]
}

// ---------------------------------------------------------------------------------------------
// provider-packages.ts
// ---------------------------------------------------------------------------------------------

#[test]
fn every_bundled_entrypoint_has_a_kind() {
    for package in CATALOG_PACKAGES {
        assert!(package_kind(package).is_some(), "{package}");
    }
    let kind = |name: &str| package_kind(&format!("@opencode/ai/providers/{name}"));
    assert_eq!(kind("openai"), Some("language"));
    assert_eq!(kind("openai/responses"), Some("language"));
    assert_eq!(kind("openai/images"), Some("image"));
    assert_eq!(kind("google/interactions"), Some("language"));
    assert_eq!(kind("google/interactions-images"), Some("image"));
    assert_eq!(kind("openai-compatible/embeddings"), Some("embedding"));
    assert_eq!(kind("openai-compatible/decisions"), Some("decision"));
    assert_eq!(kind("openai-compatible/speech"), Some("speech"));
    assert_eq!(kind("openai-compatible/transcriptions"), Some("transcription"));
    assert_eq!(kind("xai/videos"), Some("video"));
    // The hyphenated names existing configs reference are the same entrypoints.
    assert_eq!(kind("openai-compatible-responses"), Some("language"));
    // Not bundled: a custom package, an AI SDK one.
    assert_eq!(package_kind("file:///custom.js"), None);
    assert_eq!(package_kind("aisdk:@ai-sdk/openai"), None);
    assert_eq!(kind("acme/new-api"), None);
}

#[test]
fn a_tie_between_packages_goes_to_the_preferred_set_then_the_owner_then_the_name() {
    let anthropic = "@opencode/ai/providers/anthropic";
    let openai = "@opencode/ai/providers/openai/responses";
    let azure = "@opencode/ai/providers/azure/responses";
    assert_eq!(compare_package(None, anthropic, openai, None), Ordering::Less);
    assert_eq!(compare_package(Some("openai"), anthropic, openai, None), Ordering::Greater);
    assert_eq!(compare_package(Some("openai"), anthropic, openai, Some(&[anthropic])), Ordering::Less);
    assert_eq!(compare_package(Some("azure"), azure, openai, Some(&[azure, openai])), Ordering::Less);
    // An owner without a package of its own leaves the name to decide; so does an empty owner.
    assert_eq!(compare_package(Some("acme"), openai, anthropic, None), Ordering::Greater);
    assert_eq!(compare_package(Some(""), openai, anthropic, None), Ordering::Greater);
    // The commonest wins before any order is asked.
    let by_name = |a: &str, b: &str| compare_package(None, a, b, None);
    assert_eq!(most_common([openai, anthropic, openai], by_name), Some(openai));
    assert_eq!(most_common([openai, anthropic], by_name), Some(anthropic));
    assert_eq!(most_common([openai, anthropic], |a, b| compare_package(Some("openai"), a, b, None)), Some(openai));
    assert_eq!(most_common(std::iter::empty::<&str>(), by_name), None);
}

// ---------------------------------------------------------------------------------------------
// model.ts: resolveTypeDefault
// ---------------------------------------------------------------------------------------------

#[test]
fn a_chat_model_takes_the_providers_package_or_the_openai_compatible_one() {
    let none: [&ModelInfo; 0] = [];
    let acme = provider("acme", "@opencode/ai/providers/anthropic");
    assert_eq!(resolve_type_default("acme", Some(&acme), none, "chat"), default_of(Some("@opencode/ai/providers/anthropic"), None));
    assert_eq!(resolve_type_default("acme", Some(&provider("acme", "")), none, "chat"), default_of(Some(COMPATIBLE), None));
    assert_eq!(resolve_type_default("acme", None, none, "chat"), default_of(Some(COMPATIBLE), None));
    // Its siblings are never asked, whatever they run on.
    let sibling = typed("other", "chat", "@opencode/ai/providers/openai/chat", Some("https://other.test/v1"));
    assert_eq!(resolve_type_default("acme", Some(&acme), [&sibling], "chat"), default_of(Some("@opencode/ai/providers/anthropic"), None));
    // A voice session starts through the model's API, not a package.
    assert_eq!(resolve_type_default("acme", Some(&acme), none, "realtime"), TypeDefault::default());
}

#[test]
fn another_type_takes_the_providers_package_when_it_is_custom_or_serves_the_type() {
    let none: [&ModelInfo; 0] = [];
    let sibling = typed("draw", "image", "@opencode/ai/providers/openai/images", Some("https://images.test/v1"));
    for (package, kind) in [
        ("file:///custom.js", "image"),
        ("@acme/provider", "embedding"),
        ("@opencode/ai/providers/openai/images", "image"),
        ("@opencode/ai/providers/openai-compatible/embeddings", "embedding"),
        ("@opencode/ai/providers/xai/videos", "video"),
    ] {
        let acme = provider("acme", package);
        assert_eq!(resolve_type_default("acme", Some(&acme), [&sibling], kind), default_of(Some(package), None), "{package} {kind}");
    }
    // An AI SDK package is no custom one, and a bundled package of another kind doesn't serve the type: without
    // siblings of the type the provider's package stays, for want of anything better.
    for package in ["aisdk:@ai-sdk/openai", "@opencode/ai/providers/anthropic", "@opencode/ai/providers/openai/images"] {
        let acme = provider("acme", package);
        assert_eq!(resolve_type_default("acme", Some(&acme), none, "embedding"), default_of(Some(package), None), "{package}");
    }
}

#[test]
fn another_type_takes_what_most_of_its_enabled_siblings_use_with_their_base_url() {
    let acme = provider("acme", "@opencode/ai/providers/anthropic");
    let images = "@opencode/ai/providers/openai/images";
    let compatible = "@opencode/ai/providers/openai-compatible/images";
    let models = vec![
        typed("a", "image", images, Some("https://one.test/v1")),
        typed("b", "image", images, Some("https://two.test/v1")),
        typed("c", "image", images, Some("https://two.test/v1")),
        typed("d", "image", compatible, Some("https://three.test/v1")),
        // Not counted: another type, no package, an empty package, a chat model.
        typed("e", "video", "@opencode/ai/providers/xai/videos", Some("https://video.test/v1")),
        typed("f", "image", "", Some("https://four.test/v1")),
        typed("g", "chat", images, None),
    ];
    assert_eq!(resolve_type_default("acme", Some(&acme), &models, "image"), default_of(Some(images), Some("https://two.test/v1")));
    assert_eq!(
        resolve_type_default("acme", Some(&acme), &models, "video"),
        default_of(Some("@opencode/ai/providers/xai/videos"), Some("https://video.test/v1"))
    );
    // One of them without a URL: the package alone.
    let mut some = models.clone();
    some[1].settings = None;
    assert_eq!(resolve_type_default("acme", Some(&acme), &some, "image"), default_of(Some(images), None));
    // A disabled sibling doesn't vote.
    let mut off = models.clone();
    for id in [0, 1, 2] {
        off[id].enabled = false;
    }
    assert_eq!(resolve_type_default("acme", Some(&acme), &off, "image"), default_of(Some(compatible), Some("https://three.test/v1")));
    // A tie goes to the provider's own package (its canonical's when it is an alias), then to the name; equally
    // common URLs go by name.
    let tie = vec![
        typed("a", "image", "@opencode/ai/providers/xai/images", Some("https://b.test/v1")),
        typed("b", "image", images, Some("https://a.test/v1")),
        typed("c", "image", images, Some("https://0.test/v1")),
        typed("d", "image", "@opencode/ai/providers/xai/images", Some("https://c.test/v1")),
    ];
    assert_eq!(resolve_type_default("acme", Some(&acme), &tie, "image"), default_of(Some(images), Some("https://0.test/v1")));
    assert_eq!(
        resolve_type_default("xai", Some(&provider("xai", "@opencode/ai/providers/xai")), &tie, "image"),
        default_of(Some("@opencode/ai/providers/xai/images"), Some("https://b.test/v1"))
    );
    let mut alias = provider("work", "@opencode/ai/providers/anthropic");
    alias.canonical = Some("xai".into());
    assert_eq!(resolve_type_default("work", Some(&alias), &tie, "image").package.as_deref(), Some("@opencode/ai/providers/xai/images"));
}

#[test]
fn without_siblings_an_openai_compatible_provider_takes_the_entrypoint_for_the_type() {
    let none: [&ModelInfo; 0] = [];
    let acme = provider("acme", COMPATIBLE);
    for (kind, package) in [
        ("decision", "@opencode/ai/providers/openai-compatible/decisions"),
        ("embedding", "@opencode/ai/providers/openai-compatible/embeddings"),
        ("image", "@opencode/ai/providers/openai-compatible/images"),
        ("speech", "@opencode/ai/providers/openai-compatible/speech"),
    ] {
        assert_eq!(resolve_type_default("acme", Some(&acme), none, kind), default_of(Some(package), None), "{kind}");
        // The same without a provider, or with one that names no package.
        assert_eq!(resolve_type_default("acme", None, none, kind), default_of(Some(package), None), "{kind}");
        assert_eq!(resolve_type_default("acme", Some(&provider("acme", "")), none, kind), default_of(Some(package), None), "{kind}");
    }
    // Transcription over Chat Completions is a thing, so the provider's chat package stays; video has no
    // OpenAI-compatible entrypoint.
    assert_eq!(resolve_type_default("acme", Some(&acme), none, "transcription"), default_of(Some(COMPATIBLE), None));
    assert_eq!(resolve_type_default("acme", Some(&acme), none, "video"), default_of(Some(COMPATIBLE), None));
    assert_eq!(
        resolve_type_default("acme", None, none, "transcription"),
        default_of(Some("@opencode/ai/providers/openai-compatible/transcriptions"), None)
    );
    assert_eq!(resolve_type_default("acme", None, none, "video"), TypeDefault::default());
}

#[test]
fn a_model_takes_the_default_of_its_type_and_its_base_url_unless_it_has_its_own() {
    let mut acme = provider("acme", COMPATIBLE);
    acme.settings = Some(obj(json!({"baseURL": "https://acme.test/v1", "apiKey": "k"})));
    let defaults = default_of(Some("@opencode/ai/providers/openai/images"), Some("https://images.test/v1"));
    let model = effective_model_with(&typed("draw", "image", "", None), Some(&acme), Some(&defaults));
    assert_eq!(model.package.as_deref(), Some("@opencode/ai/providers/openai/images"));
    assert_eq!(model.settings.as_ref().unwrap()["baseURL"], "https://images.test/v1");
    assert_eq!(model.settings.as_ref().unwrap()["apiKey"], "k");
    // Its own URL and package stay.
    let own = typed("draw", "image", "@opencode/ai/providers/xai/images", Some("https://own.test/v1"));
    let model = effective_model_with(&own, Some(&acme), Some(&defaults));
    assert_eq!(model.package.as_deref(), Some("@opencode/ai/providers/xai/images"));
    assert_eq!(model.settings.as_ref().unwrap()["baseURL"], "https://own.test/v1");
    // No default URL: the provider's.
    let model = effective_model_with(&typed("draw", "image", "", None), Some(&acme), Some(&default_of(Some(COMPATIBLE), None)));
    assert_eq!(model.settings.as_ref().unwrap()["baseURL"], "https://acme.test/v1");
}

#[test]
fn the_catalog_lists_each_model_on_the_package_of_its_type() {
    let images = "@opencode/ai/providers/openai/images";
    let catalog = build(vec![providers(|e| {
        e.update("acme", |p| {
            p.package = COMPATIBLE.into();
            p.settings = Some(obj(json!({"baseURL": "https://acme.test/v1"})));
        });
        e.update_model("acme", "chat", |_| {});
        e.update_model("acme", "embed", |m| m.kind = Some("embedding".into()));
        e.update_model("acme", "listen", |m| m.kind = Some("transcription".into()));
        e.update_model("acme", "voice", |m| m.kind = Some("realtime".into()));
        for id in ["draw-1", "draw-2"] {
            e.update_model("acme", id, |m| {
                m.kind = Some("image".into());
                m.package = Some(images.into());
                m.settings = Some(obj(json!({"baseURL": "https://images.test/v1"})));
            });
        }
        e.update_model("acme", "draw-3", |m| m.kind = Some("image".into()));
        // A provider whose package serves images: its image models run on it, its chat models too (nothing better
        // is known), and a provider without a package is OpenAI-compatible.
        e.update("studio", |p| p.package = images.into());
        e.update_model("studio", "draw", |m| m.kind = Some("image".into()));
        e.update("bare", |_| {});
        e.update_model("bare", "chat", |_| {});
        e.update_model("bare", "speak", |m| m.kind = Some("speech".into()));
    })]);
    let of = |kind: &str, id: &str| {
        let models = catalog.available_models_of(&[kind.to_string()]);
        let model = models.iter().find(|m| m.id == id).unwrap_or_else(|| panic!("{kind} {id}"));
        (model.package.clone().unwrap_or_default(), model.settings.as_ref().and_then(|s| s.get("baseURL")).cloned())
    };
    assert_eq!(catalog.model("acme", "chat").unwrap().package.as_deref(), Some(COMPATIBLE));
    assert_eq!(of("embedding", "embed"), ("@opencode/ai/providers/openai-compatible/embeddings".to_string(), Some(json!("https://acme.test/v1"))));
    assert_eq!(of("transcription", "listen"), (COMPATIBLE.to_string(), Some(json!("https://acme.test/v1"))));
    assert_eq!(of("image", "draw-3"), (images.to_string(), Some(json!("https://images.test/v1"))));
    assert_eq!(of("image", "draw-1"), (images.to_string(), Some(json!("https://images.test/v1"))));
    let voice = catalog.available_models_of(&["realtime".to_string()]);
    assert_eq!(voice.iter().map(|m| (m.id.as_str(), m.package.as_deref())).collect::<Vec<_>>(), [("voice", None)]);
    assert_eq!(of("image", "draw").0, images);
    assert_eq!(catalog.model("bare", "chat").unwrap().package.as_deref(), Some(COMPATIBLE));
    assert_eq!(of("speech", "speak").0, "@opencode/ai/providers/openai-compatible/speech");
}

// ---------------------------------------------------------------------------------------------
// model.ts: isFree
// ---------------------------------------------------------------------------------------------

#[test]
fn a_model_is_free_only_when_it_is_priced_at_nothing() {
    let with = |cost: Vec<Cost>| {
        let mut m = ModelInfo::default_for("opencode", "m");
        m.cost = cost;
        m
    };
    // A model a plugin registered without prices, or an image model, is unpriced rather than free.
    assert!(ModelInfo::default_for("opencode", "m").cost.is_empty());
    assert!(!is_free(&with(vec![])));
    assert!(is_free(&with(cost(0.0, 0.0))));
    // Only the input price counts.
    assert!(is_free(&with(cost(0.0, 1.0))));
    assert!(!is_free(&with(cost(1.0, 0.0))));
    // Every tier has to be free.
    let mut tiers = cost(0.0, 0.0);
    tiers.extend(cost(2.0, 4.0));
    assert!(!is_free(&with(tiers)));
}

// ---------------------------------------------------------------------------------------------
// config/plugin/provider.ts
// ---------------------------------------------------------------------------------------------

/// P10's own example: a config model with `type: "embedding"` and no package runs on the embeddings entrypoint.
#[test]
fn a_configured_model_of_another_type_without_a_package_takes_the_entrypoint_for_its_type() {
    let catalog = build(vec![Box::new(ConfigProviders::from_value(&json!({"local": {
        "package": COMPATIBLE,
        "settings": {"baseURL": "http://127.0.0.1:9/v1", "apiKey": "k"},
        "models": {
            "chat": {},
            "embed": {"type": "embedding"},
            "judge": {"type": "decision"},
            "draw": {"type": "image"},
            "draw-xai": {"type": "image", "package": "@opencode/ai/providers/xai/images"},
            "listen": {"type": "transcription"}
        }
    }})))]);
    let package = |kind: &str, id: &str| {
        catalog.available_models_of(&[kind.to_string()]).iter().find(|m| m.id == id).and_then(|m| m.package.clone())
    };
    assert_eq!(catalog.model("local", "chat").unwrap().package.as_deref(), Some(COMPATIBLE));
    assert_eq!(package("embedding", "embed").as_deref(), Some("@opencode/ai/providers/openai-compatible/embeddings"));
    assert_eq!(package("decision", "judge").as_deref(), Some("@opencode/ai/providers/openai-compatible/decisions"));
    // The one image model that names a package decides for the other.
    assert_eq!(package("image", "draw").as_deref(), Some("@opencode/ai/providers/xai/images"));
    assert_eq!(package("transcription", "listen").as_deref(), Some(COMPATIBLE));
}

/// The fields of every configured model apply before any variant is spelled, so a model's reasoning options are
/// spelled for the package it ends up on: here the default of its type, which a later sibling in the same document
/// decides, and which a disabled sibling has no say in.
#[test]
fn configured_reasoning_is_spelled_for_the_package_the_model_ends_up_on() {
    let reasoning = json!({"supported": true, "effort": ["low", "high"]});
    let catalog = build(vec![Box::new(ConfigProviders::from_value(&json!({"acme": {
        "package": "@opencode/ai/providers/anthropic",
        "models": {
            "think": {"capabilities": {"reasoning": reasoning}},
            "compatible": {"package": COMPATIBLE, "capabilities": {"reasoning": reasoning}},
            "responses": {"package": "@opencode/ai/providers/openai/responses", "capabilities": {"reasoning": reasoning}}
        }
    }})))]);
    let variants = |id: &str| serde_json::to_value(&catalog.model("acme", id).unwrap().variants).unwrap();
    // Messages spells an effort with adaptive thinking; Chat Completions and Responses as `reasoningEffort`.
    assert_eq!(variants("think")[0]["id"], "low");
    assert!(variants("think")[0]["settings"].get("thinking").is_some(), "{}", variants("think"));
    assert_eq!(variants("compatible"), json!([{"id": "low", "settings": {"reasoningEffort": "low"}}, {"id": "high", "settings": {"reasoningEffort": "high"}}]));
    assert_eq!(variants("responses")[1]["settings"]["reasoningEffort"], "high");
    assert!(variants("responses")[1]["settings"].get("thinking").is_none());
}

/// An alias whose own package differs from its catalog model's gets variants spelled for the new package, and one
/// on the same package keeps the base's. Only the model's own `package` counts: a
/// provider-level package over a model that names none changes nothing.
#[test]
fn an_alias_on_another_package_is_respelled_and_one_on_the_same_package_is_not() {
    let kept = json!([{"id": "kept", "settings": {"thinking": {"type": "adaptive"}, "effort": "high"}}]);
    let base = |e: &mut ProviderEditor| {
        e.update("source", |p| p.package = "@opencode/ai/providers/anthropic".into());
        e.update_model("source", "pinned", |m| {
            m.package = Some("@opencode/ai/providers/anthropic".into());
            m.variants = serde_json::from_value(kept.clone()).unwrap();
        });
        e.update_model("source", "plain", |m| m.variants = serde_json::from_value(kept.clone()).unwrap());
    };
    let catalog = build(vec![
        providers(base),
        Box::new(ConfigProviders::from_value(&json!({
            "same": {"canonical": "source", "models": {"pinned": {}, "plain": {}}},
            // A provider package clears the package an alias inherits.
            "moved": {"canonical": "source", "package": COMPATIBLE, "models": {"pinned": {}, "plain": {}}},
            "own": {"canonical": "source", "models": {"pinned": {"package": COMPATIBLE}}}
        }))),
    ]);
    assert_eq!(catalog.provider("same").unwrap().canonical.as_deref(), Some("source"));
    let ids = |pid: &str, id: &str| catalog.model(pid, id).unwrap().variants.iter().map(|v| v.id.clone()).collect::<Vec<_>>();
    assert_eq!(ids("same", "pinned"), ["kept"]);
    assert_eq!(ids("same", "plain"), ["kept"]);
    assert_eq!(catalog.model("moved", "pinned").unwrap().package.as_deref(), Some(COMPATIBLE));
    // Chat Completions' own spelling of an effort, in place of the Messages one the base carried.
    assert_eq!(ids("moved", "pinned"), ["low", "medium", "high"]);
    assert_eq!(ids("own", "pinned"), ["low", "medium", "high"]);
    let low = serde_json::to_value(&catalog.model("own", "pinned").unwrap().variants[0]).unwrap();
    assert_eq!(low, json!({"id": "low", "settings": {"reasoningEffort": "low"}}));
    // The base named no package, and neither does the alias: its variants stay, Messages spellings and all.
    assert_eq!(catalog.model("moved", "plain").unwrap().package.as_deref(), Some(COMPATIBLE));
    assert_eq!(ids("moved", "plain"), ["kept"]);
}

/// 2.7.0 (#75464): the canonical kept is the source's own when it has one, so an alias of an alias names the provider
/// at the end of the chain.
#[test]
fn a_canonical_is_followed_to_the_end_of_the_chain() {
    let catalog = build(vec![
        providers(|e| {
            e.update("root", |p| {
                p.name = "Root".into();
                p.package = "@opencode/ai/providers/anthropic".into();
            });
            e.update_model("root", "m", |m| m.name = "Root Model".into());
        }),
        Box::new(ConfigProviders::from_value(&json!({
            "first": {"canonical": "root", "models": {"m": {}}},
            "second": {"canonical": "first", "models": {"m": {}}}
        }))),
    ]);
    assert_eq!(catalog.provider("first").unwrap().canonical.as_deref(), Some("root"));
    assert_eq!(catalog.provider("second").unwrap().canonical.as_deref(), Some("root"));
    assert_eq!(catalog.provider("second").unwrap().package, "@opencode/ai/providers/anthropic");
    let model = catalog.model("second", "m").unwrap();
    assert_eq!(model.name, "Root Model");
    assert_eq!(model.canonical.as_deref(), Some("root"));
}

/// A later document that repeats a provider's `canonical` leaves it as the earlier one made it; one that names
/// another provider copies the new source, and its models start again from that source, or from the default model
/// when the source has none by that name.
#[test]
fn a_repeated_canonical_keeps_the_provider_and_a_new_one_resets_it() {
    let setup = |e: &mut ProviderEditor| {
        for (id, name) in [("one", "One"), ("two", "Two")] {
            e.update(id, |p| {
                p.name = name.into();
                p.package = COMPATIBLE.into();
                p.settings = Some(obj(json!({"baseURL": format!("https://{id}.test/v1")})));
            });
        }
        e.update_model("one", "m", |m| {
            m.name = "One M".into();
            m.family = Some("one-family".into());
            m.limit.context = 1000;
        });
        e.update_model("one", "shared", |m| m.name = "One Shared".into());
        e.update_model("two", "shared", |m| m.name = "Two Shared".into());
    };
    let first = json!({"work": {"canonical": "one", "name": "Work", "models": {"m": {"limit": {"output": 10}}, "shared": {}}}});
    // The same canonical again: nothing is copied over what the first document made.
    let catalog = build(vec![
        providers(setup),
        Box::new(ConfigProviders::from_documents(&[first.clone(), json!({"work": {"canonical": "one", "models": {"m": {"family": "mine"}}}})])),
    ]);
    let work = catalog.provider("work").unwrap();
    assert_eq!((work.name.as_str(), work.canonical.as_deref()), ("Work", Some("one")));
    let m = catalog.model("work", "m").unwrap();
    assert_eq!((m.name.as_str(), m.family.as_deref(), m.limit.context, m.limit.output), ("One M", Some("mine"), 1000, 10));
    // Another canonical: the provider is the new source's, a model the source has starts from it, and one it doesn't
    // have starts from the default model, keeping nothing of the first source.
    let catalog = build(vec![
        providers(setup),
        Box::new(ConfigProviders::from_documents(&[
            first,
            json!({"work": {"canonical": "two", "models": {"m": {"family": "mine"}, "shared": {}}}}),
        ])),
    ]);
    let work = catalog.provider("work").unwrap();
    assert_eq!((work.name.as_str(), work.canonical.as_deref()), ("Two", Some("two")));
    assert_eq!(work.settings.as_ref().unwrap()["baseURL"], "https://two.test/v1");
    assert_eq!(catalog.model("work", "shared").unwrap().name, "Two Shared");
    let m = catalog.model("work", "m").unwrap();
    assert_eq!((m.name.as_str(), m.family.as_deref()), ("m", Some("mine")));
    assert_eq!(m.limit.context, ModelInfo::default_for("work", "m").limit.context);
}

/// Cost and `disabled` belong to the fields pass (2.7.0), and an alias keeps its source's type.
#[test]
fn configured_cost_and_disabled_apply_with_the_fields_and_an_alias_keeps_its_type() {
    let catalog = build(vec![
        providers(|e| {
            e.update("source", |p| p.package = COMPATIBLE.into());
            e.update_model("source", "draw", |m| {
                m.kind = Some("image".into());
                m.package = Some("@opencode/ai/providers/openai/images".into());
            });
            e.update_model("source", "chat", |_| {});
        }),
        Box::new(ConfigProviders::from_value(&json!({"work": {
            "canonical": "source",
            "models": {
                "picture": {"modelID": "draw"},
                "priced": {"modelID": "chat", "cost": {"input": 1, "output": 2}},
                "off": {"modelID": "chat", "disabled": true}
            }
        }}))),
    ]);
    let images = catalog.available_models_of(&["image".to_string()]);
    let picture = images.iter().find(|m| m.provider_id == "work" && m.id == "picture").unwrap();
    assert_eq!((picture.model_id.as_str(), picture.package.as_deref()), ("draw", Some("@opencode/ai/providers/openai/images")));
    assert!(catalog.model("work", "picture").is_none());
    let priced = catalog.model("work", "priced").unwrap();
    assert_eq!(priced.cost, cost(1.0, 2.0));
    assert!(!catalog.model("work", "off").unwrap().enabled);
    assert!(catalog.available_models().iter().all(|m| m.id != "off"));
}

/// The tool-list changes a route applies to a running conversation pass through the overlay like any other
/// compatibility key.
#[test]
fn the_overlay_carries_tool_updates_with_the_other_compatibility_keys() {
    let catalog = build(vec![
        providers(|e| {
            e.update("acme", |p| p.package = COMPATIBLE.into());
            e.update_model("acme", "base", |m| {
                m.compatibility = Some(serde_json::from_value(json!({"supportsToolUpdates": ["add", "remove", "replace"], "streamUsage": false})).unwrap())
            });
        }),
        Box::new(ConfigProviders::from_value(&json!({"acme": {"settings": {"baseURL": "https://acme.test/v1", "apiKey": "test"}, "models": {
            "base": {"compatibility": {"supportsPromptCacheKey": true}},
            "narrow": {"modelID": "base", "compatibility": {"supportsToolUpdates": ["add"]}},
            "none": {"modelID": "base", "compatibility": {"supportsToolUpdates": []}}
        }}}))),
    ]);
    let compatibility = |id: &str| serde_json::to_value(&catalog.model("acme", id).unwrap().compatibility).unwrap();
    assert_eq!(compatibility("base"), json!({"supportsPromptCacheKey": true, "streamUsage": false, "supportsToolUpdates": ["add", "remove", "replace"]}));
    assert_eq!(compatibility("narrow")["supportsToolUpdates"], json!(["add"]));
    assert_eq!(compatibility("none")["supportsToolUpdates"], json!([]));

    // `withoutToolUpdates`: a resolved model only has the list while the opt-in `tool_updates` is on.
    for tool_updates in [false, true] {
        let options = oc_ai::catalog::resolve::ResolveOptions { tool_updates, ..Default::default() };
        let resolved = catalog.resolve_with("acme", "base", None, None, &options).unwrap();
        let compatibility = resolved.language_model.compatibility.unwrap();
        assert_eq!(compatibility.supports_tool_updates.is_some(), tool_updates);
        assert_eq!(compatibility.stream_usage, Some(false));
    }
}

// ---------------------------------------------------------------------------------------------
// The catalog the 2.7.0 binary embeds
// ---------------------------------------------------------------------------------------------

/// Stands where `packages/ai/test/catalog.test.ts` would: every package the bundled catalog names is one this build
/// has, each non-chat model's package serves its type, and the type defaults leave no listed model without one.
#[test]
fn every_package_the_bundled_catalog_names_is_bundled_and_serves_its_models_type() {
    let data = bundled();
    fn serves(kind: &str) -> &str {
        if kind == "chat" { "language" } else { kind }
    }
    let mut unpackaged = 0;
    for snapshot in data.iter() {
        // Seven providers run on an AI SDK package, which the bridge loads.
        let package = snapshot.info.package.as_str();
        assert!(package.starts_with("aisdk:") || package_kind(package).is_some(), "{}: {package}", snapshot.info.id);
        for model in snapshot.models.iter() {
            let kind = model.kind.as_deref().unwrap_or("chat");
            let Some(package) = model.package.as_deref() else {
                unpackaged += 1;
                continue;
            };
            let Some(package_kind) = package_kind(package) else { panic!("{}/{}: {package}", snapshot.info.id, model.id) };
            if kind == "realtime" {
                continue;
            }
            // Transcription also runs over a language entrypoint (Chat Completions with audio input).
            let ok = package_kind == serves(kind) || (kind == "transcription" && package_kind == "language");
            assert!(ok, "{}/{} ({kind}): {package}", snapshot.info.id, model.id);
        }
    }
    assert!(unpackaged > 0);
    // Materialized with every provider on: each chat model ends up on a language package.
    let mut plugins: Vec<Box<dyn CatalogPlugin>> = vec![providers(|e| {
        for snapshot in bundled().iter() {
            let mut info = snapshot.info.clone();
            info.activation = oc_ai::catalog::types::Activation::Enabled;
            e.add(info, snapshot.models.to_vec(), None);
        }
    })];
    let catalog = Catalog::build(&mut plugins, &Access::new());
    // 10,674 chat models, six of them listed twice under one ID (four of Vercel's, one of Databricks', one of
    // Superbot's): the later entry stands, as in upstream's map.
    assert_eq!(catalog.models().len(), 10_668);
    for model in catalog.models() {
        let package = model.package.as_deref().unwrap_or_else(|| panic!("{}/{}", model.provider_id, model.id));
        let ok = package.starts_with("aisdk:") || package_kind(package) == Some("language");
        assert!(ok, "{}/{}: {package}", model.provider_id, model.id);
    }
    for kind in ["image", "video", "embedding", "decision", "speech", "transcription"] {
        for model in catalog.available_models_of(&[kind.to_string()]) {
            let package = model.package.as_deref().unwrap_or_else(|| panic!("{}/{}", model.provider_id, model.id));
            let found = package_kind(package);
            let ok = package.starts_with("aisdk:") || found == Some(kind) || (kind == "transcription" && found == Some("language"));
            assert!(ok, "{}/{} ({kind}): {package}", model.provider_id, model.id);
        }
    }
}
