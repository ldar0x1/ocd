//! Whole child environments built as maps (`util/src/cross-spawn-spawner.ts` `env`, 2.7.0 #76133).
//!
//! Windows ignores case in variable names. A child given two spellings keeps only one, which could be the host's: a
//! map holding the host's `Path` and an override's `PATH` hands both to the child, and which one it keeps depends on
//! the order they are written in. So before an override is set, every other spelling of its name is removed.
//!
//! `std::process::Command` already compares names this way for variables set on top of the inherited environment;
//! these helpers are for environments ocd builds itself and then gives to a child in full (the shell tool's, a
//! session's replacement environment, a hook's).

use std::collections::{BTreeMap, HashMap, HashSet};

/// Whether variable names ignore case on this platform.
pub const IGNORES_CASE: bool = cfg!(windows);

/// A whole environment as a map of names to values.
pub trait Vars {
    fn names(&self) -> Vec<String>;
    fn unset(&mut self, name: &str);
    fn put(&mut self, name: String, value: String);
}

impl Vars for HashMap<String, String> {
    fn names(&self) -> Vec<String> {
        self.keys().cloned().collect()
    }
    fn unset(&mut self, name: &str) {
        self.remove(name);
    }
    fn put(&mut self, name: String, value: String) {
        self.insert(name, value);
    }
}

impl Vars for BTreeMap<String, String> {
    fn names(&self) -> Vec<String> {
        self.keys().cloned().collect()
    }
    fn unset(&mut self, name: &str) {
        self.remove(name);
    }
    fn put(&mut self, name: String, value: String) {
        self.insert(name, value);
    }
}

/// Sets `overrides` over `env` (`{ ...env, ...overrides }`). Where names ignore case, every name in `env` that equals
/// an override's name ignoring case is removed first, so the override replaces it whatever its spelling.
pub fn overlay_on<K: Into<String>, V: Into<String>>(ignore_case: bool, env: &mut impl Vars, overrides: impl IntoIterator<Item = (K, V)>) {
    let overrides: Vec<(String, String)> = overrides.into_iter().map(|(k, v)| (k.into(), v.into())).collect();
    if ignore_case {
        let names: HashSet<String> = overrides.iter().map(|(name, _)| name.to_uppercase()).collect();
        for name in env.names() {
            if names.contains(&name.to_uppercase()) {
                env.unset(&name);
            }
        }
    }
    for (name, value) in overrides {
        env.put(name, value);
    }
}

/// [`overlay_on`] by this platform's rule.
pub fn overlay<K: Into<String>, V: Into<String>>(env: &mut impl Vars, overrides: impl IntoIterator<Item = (K, V)>) {
    overlay_on(IGNORES_CASE, env, overrides)
}

/// Sets one variable over `env`, replacing every spelling of its name where names ignore case.
pub fn set(env: &mut impl Vars, name: &str, value: impl Into<String>) {
    overlay(env, [(name, value.into())])
}

/// The value of `name`, by any spelling where names ignore case.
pub fn get_on<'a>(ignore_case: bool, env: &'a HashMap<String, String>, name: &str) -> Option<&'a String> {
    if let Some(value) = env.get(name) {
        return Some(value);
    }
    if !ignore_case {
        return None;
    }
    let wanted = name.to_uppercase();
    env.iter().find(|(key, _)| key.to_uppercase() == wanted).map(|(_, value)| value)
}

/// After something that received `before` returned `env` (a plugin hook given the environment as an object): a name
/// it added replaces the other spellings that were there before, where names ignore case.
pub fn settle_added_on(ignore_case: bool, before: &HashSet<String>, env: &mut HashMap<String, String>) {
    if !ignore_case {
        return;
    }
    let added: HashSet<String> = env.keys().filter(|name| !before.contains(*name)).map(|name| name.to_uppercase()).collect();
    if added.is_empty() {
        return;
    }
    env.retain(|name, _| !before.contains(name) || !added.contains(&name.to_uppercase()));
}

/// [`settle_added_on`] by this platform's rule.
pub fn settle_added(before: &HashSet<String>, env: &mut HashMap<String, String>) {
    settle_added_on(IGNORES_CASE, before, env)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn host() -> HashMap<String, String> {
        HashMap::from([("Path".to_string(), "C:\\host".to_string()), ("ComSpec".to_string(), "cmd.exe".to_string()), ("HOME".to_string(), "h".to_string())])
    }

    fn sorted(env: &HashMap<String, String>) -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = env.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        out.sort();
        out
    }

    fn pairs(list: &[(&str, &str)]) -> Vec<(String, String)> {
        list.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    /// 2.7.0 (#76133): an override's name replaces the host's whatever its case, so the child is never given two
    /// spellings of one variable.
    #[test]
    fn an_override_replaces_every_spelling_of_its_name_where_names_ignore_case() {
        let mut env = host();
        overlay_on(true, &mut env, [("PATH", "C:\\mine"), ("comspec", "pwsh.exe"), ("NEW", "1")]);
        assert_eq!(sorted(&env), pairs(&[("HOME", "h"), ("NEW", "1"), ("PATH", "C:\\mine"), ("comspec", "pwsh.exe")]));
        // The same spelling is simply replaced.
        overlay_on(true, &mut env, [("HOME", "other")]);
        assert_eq!(env.get("HOME").map(String::as_str), Some("other"));
        assert_eq!(env.len(), 4);
    }

    /// Elsewhere names keep their case: `Path` and `PATH` are two variables.
    #[test]
    fn names_that_differ_in_case_stay_apart_where_case_matters() {
        let mut env = host();
        overlay_on(false, &mut env, [("PATH", "/mine")]);
        assert_eq!(env.get("Path").map(String::as_str), Some("C:\\host"));
        assert_eq!(env.get("PATH").map(String::as_str), Some("/mine"));
        assert_eq!(env.len(), 4);
    }

    #[test]
    fn overlays_a_sorted_map_too() {
        let mut env: BTreeMap<String, String> = BTreeMap::from([("Path".to_string(), "host".to_string())]);
        overlay_on(true, &mut env, [("PATH", "mine")]);
        assert_eq!(env.into_iter().collect::<Vec<_>>(), pairs(&[("PATH", "mine")]));
    }

    #[test]
    fn reads_a_name_by_any_spelling_where_names_ignore_case() {
        let env = host();
        assert_eq!(get_on(true, &env, "PATH").map(String::as_str), Some("C:\\host"));
        assert_eq!(get_on(false, &env, "PATH"), None);
        assert_eq!(get_on(false, &env, "Path").map(String::as_str), Some("C:\\host"));
    }

    /// A hook handed the environment as an object adds `PATH` beside the host's `Path`: its name wins.
    #[test]
    fn a_name_a_hook_added_replaces_the_spellings_that_were_there() {
        let before: HashSet<String> = host().into_keys().collect();
        let mut env = host();
        env.insert("PATH".into(), "C:\\hook".into());
        env.insert("EXTRA".into(), "1".into());
        let mut kept = env.clone();
        settle_added_on(true, &before, &mut env);
        assert_eq!(sorted(&env), pairs(&[("ComSpec", "cmd.exe"), ("EXTRA", "1"), ("HOME", "h"), ("PATH", "C:\\hook")]));
        // A hook that only changed values, or a platform where case matters, leaves every name.
        settle_added_on(false, &before, &mut kept);
        assert_eq!(kept.len(), 5);
        let mut same = host();
        same.insert("Path".into(), "C:\\changed".into());
        settle_added_on(true, &before, &mut same);
        assert_eq!(same.get("Path").map(String::as_str), Some("C:\\changed"));
    }

    /// The reason for all of this, on the platform it happens on: a child started with a whole environment that
    /// holds the host's spelling and an override's sees the override's value.
    #[cfg(windows)]
    #[test]
    fn a_child_sees_the_override_whatever_the_hosts_spelling() {
        let mut env: HashMap<String, String> = std::env::vars().collect();
        // The host's spelling, whatever it is, and a second one of our own.
        env.insert("Ocd_Case_Probe".into(), "host".into());
        overlay(&mut env, [("OCD_CASE_PROBE", "override")]);
        assert!(!env.contains_key("Ocd_Case_Probe"));
        let comspec = std::env::var("ComSpec").unwrap_or_else(|_| "cmd.exe".into());
        let output = std::process::Command::new(comspec).args(["/d", "/c", "echo %OCD_CASE_PROBE%"]).env_clear().envs(&env).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "override");
        // `PATH` itself: the override is the only spelling left.
        let mut env: HashMap<String, String> = std::env::vars().collect();
        overlay(&mut env, [("PATH", "C:\\ocd-case-probe")]);
        assert_eq!(env.keys().filter(|name| name.eq_ignore_ascii_case("PATH")).count(), 1);
        assert_eq!(get_on(true, &env, "path").map(String::as_str), Some("C:\\ocd-case-probe"));
    }
}
