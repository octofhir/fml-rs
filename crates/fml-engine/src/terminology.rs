//! ConceptMaps for the `translate` transform.

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::hash::{BuildHasher, RandomState};
use std::pin::Pin;
use std::sync::{Arc, Mutex, Weak};

use fml_model::StructureMap;
use serde_json::Value;

/// A future a [`TranslateService`] returns.
pub type TranslateFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Option<Translation>, String>> + 'a>>;

/// A terminology service that runs `ConceptMap/$translate` (transforms.md, "translate"), for the
/// ConceptMaps the engine does not hold itself: a FHIR server's own ConceptMaps, or an external
/// terminology server.
pub trait TranslateService {
    /// Translates `code` from `system` (when known) with the ConceptMap at `url`. `Ok(None)`: no
    /// translation; an error when the service fails or the translation is ambiguous.
    fn translate<'a>(
        &'a self,
        url: &'a str,
        system: Option<&'a str>,
        code: &'a str,
    ) -> TranslateFuture<'a>;
}

/// Finds ConceptMaps by canonical URL, for `translate(value, 'url', output)`.
pub trait ConceptMapResolver {
    fn resolve(&self, url: &str) -> Option<Arc<Value>>;
}

/// No ConceptMaps besides those contained in the map.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoConceptMaps;

impl ConceptMapResolver for NoConceptMaps {
    fn resolve(&self, _url: &str) -> Option<Arc<Value>> {
        None
    }
}

/// A fixed set of ConceptMaps (FHIR R4 or R5 JSON), found by `url`, `url|version`, and by the
/// canonical URLs they replace (`relatedArtifact` of type `predecessor`), so maps that still use
/// an old canonical find the renamed ConceptMap.
#[derive(Debug, Default, Clone)]
pub struct ConceptMapSet {
    by_url: HashMap<String, Arc<Value>>,
}

impl ConceptMapSet {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a ConceptMap; other resources are ignored. Returns whether it was one.
    pub fn add(&mut self, concept_map: Value) -> bool {
        if concept_map["resourceType"] != "ConceptMap" {
            return false;
        }
        let concept_map = Arc::new(concept_map);
        let mut keys = Vec::new();
        if let Some(url) = concept_map["url"].as_str() {
            keys.push(url.to_owned());
            if let Some(version) = concept_map["version"].as_str() {
                keys.push(format!("{url}|{version}"));
            }
        }
        for artifact in concept_map["relatedArtifact"]
            .as_array()
            .into_iter()
            .flatten()
        {
            if artifact["type"] == "predecessor"
                && let Some(resource) = artifact["resource"].as_str()
            {
                keys.push(resource.to_owned());
            }
        }
        for key in keys {
            self.by_url
                .entry(key)
                .or_insert_with(|| concept_map.clone());
        }
        true
    }

    pub fn len(&self) -> usize {
        self.by_url.len()
    }

    pub fn is_empty(&self) -> bool {
        self.by_url.is_empty()
    }
}

impl ConceptMapResolver for ConceptMapSet {
    fn resolve(&self, url: &str) -> Option<Arc<Value>> {
        self.by_url
            .get(url)
            .or_else(|| self.by_url.get(url.split('|').next().unwrap_or(url)))
            .cloned()
    }
}

/// The result of translating a code: the target system and the mapped target entry.
#[derive(Debug, Clone, PartialEq)]
pub struct Translation {
    pub system: Option<String>,
    pub code: Option<String>,
    pub display: Option<String>,
}

/// A group belongs to one immutable map allocation. Its slot identifies
/// both the contained map (zero for a resolved map) and the group in it.
/// Weak ownership prevents address reuse without retaining a dropped map.
struct GroupIndex<T> {
    owner: Weak<T>,
    slot: (usize, usize),
    scanned: usize,
    positions: Option<Positions>,
}

/// One allocation per group. Sort equal hashes by source position so that
/// duplicate codes keep their first entry. Always verify the actual string.
struct Positions {
    hasher: RandomState,
    entries: Vec<(u64, usize)>,
}

impl Positions {
    fn new(elements: &[Value]) -> Self {
        let hasher = RandomState::new();
        let mut entries = Vec::with_capacity(elements.len());
        for (i, element) in elements.iter().enumerate() {
            if let Some(code) = element["code"].as_str() {
                entries.push((hasher.hash_one(code), i));
            }
        }
        entries.sort_unstable();
        Self { hasher, entries }
    }

    fn get(&self, elements: &[Value], code: &str) -> Option<usize> {
        let hash = self.hasher.hash_one(code);
        let start = self.entries.partition_point(|&(key, _)| key < hash);
        self.entries[start..]
            .iter()
            .take_while(|&&(key, _)| key == hash)
            .map(|&(_, i)| i)
            .find(|&i| elements[i]["code"].as_str() == Some(code))
    }
}

/// A small per-engine cache for repeated lookups in large ConceptMap groups.
/// The owner is either the resolved ConceptMap or the containing StructureMap.
pub(crate) struct CodeIndexes<T>(Mutex<VecDeque<GroupIndex<T>>>);

impl<T> Default for CodeIndexes<T> {
    fn default() -> Self {
        Self(Mutex::default())
    }
}

fn linear(elements: &[Value], code: &str) -> Option<usize> {
    elements
        .iter()
        .position(|element| element["code"].as_str() == Some(code))
}

impl<T> CodeIndexes<T> {
    fn find(
        &self,
        owner: &Arc<T>,
        slot: (usize, usize),
        elements: &[Value],
        code: &str,
    ) -> Option<usize> {
        // Up to 8 groups of 4096 fixed-size positions. Small groups
        // bypass the lock and use the same scan as the standalone API.
        if !(128..=4096).contains(&elements.len()) {
            return linear(elements, code);
        }
        // Another transform can scan independently while an index is built.
        let Ok(mut groups) = self.0.try_lock() else {
            return linear(elements, code);
        };
        let index = match groups
            .iter_mut()
            .find(|g| g.slot == slot && g.owner.as_ptr() == Arc::as_ptr(owner))
        {
            Some(index) => index,
            None => {
                if groups.len() == 8 {
                    groups.pop_front();
                }
                groups.push_back(GroupIndex {
                    owner: Arc::downgrade(owner),
                    slot,
                    scanned: 0,
                    positions: None,
                });
                groups.back_mut().unwrap()
            }
        };
        // Delay the build until repeated scans have cost eight full passes.
        // A frequently requested code near the start can stay cheap.
        if index.scanned < elements.len() * 8 {
            let hit = linear(elements, code);
            index.scanned += hit.map_or(elements.len(), |i| i + 1);
            return hit;
        }
        index
            .positions
            .get_or_insert_with(|| Positions::new(elements))
            .get(elements, code)
    }
}

impl CodeIndexes<Value> {
    pub(crate) fn resolved(
        &self,
        map: &Arc<Value>,
        system: Option<&str>,
        code: &str,
    ) -> Result<Option<Translation>, String> {
        translate_with(map, system, code, |group, elements| {
            self.find(map, (0, group), elements, code)
        })
    }
}

impl CodeIndexes<StructureMap> {
    pub(crate) fn contained(
        &self,
        owner: &Arc<StructureMap>,
        slot: usize,
        system: Option<&str>,
        code: &str,
    ) -> Result<Option<Translation>, String> {
        translate_with(&owner.contained[slot], system, code, |group, elements| {
            self.find(owner, (slot, group), elements, code)
        })
    }
}

/// Translates `code` (from `system`, when known) with a ConceptMap in R5 or R4 form, as the
/// reference engine does: the first element for the code, and among its targets the one whose
/// relationship is `related-to`, `equivalent` or `source-is-narrower-than-target` (or none);
/// several such targets are ambiguous. Without an element for the code, the group's unmapped
/// rule applies (`use-source-code`, `fixed`, R4 `provided`). `Ok(None)`: the ConceptMap does not
/// know the code, and the reference engine leaves the target unset. An element whose targets are
/// all unrelated is an error. An explicit `noMap` is also an error, even when the group
/// has an unmapped fallback. A narrower target is never chosen implicitly.
pub fn translate(
    concept_map: &Value,
    system: Option<&str>,
    code: &str,
) -> Result<Option<Translation>, String> {
    translate_with(concept_map, system, code, |_, elements| {
        linear(elements, code)
    })
}

fn translate_with(
    concept_map: &Value,
    system: Option<&str>,
    code: &str,
    mut find: impl FnMut(usize, &[Value]) -> Option<usize>,
) -> Result<Option<Translation>, String> {
    fn base(uri: &str) -> &str {
        uri.split_once('|').map_or(uri, |(canonical, _)| canonical)
    }
    for (group_index, group) in concept_map["group"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
    {
        if let (Some(system), Some(source)) = (system, group["source"].as_str())
            && base(source) != base(system)
        {
            continue;
        }
        let target_system = || group["target"].as_str().map(|uri| base(uri).to_owned());
        let elements = group["element"].as_array().map_or(&[][..], Vec::as_slice);
        if let Some(i) = find(group_index, elements) {
            let element = &elements[i];
            if element["noMap"] == true {
                return Err(format!("`{code}` explicitly has no mapping (noMap = true)"));
            }
            let targets = element["target"].as_array().map_or(&[][..], Vec::as_slice);
            let mut accepted = targets.iter().filter(|target| usable(target));
            let Some(target) = accepted.next() else {
                if !targets.is_empty()
                    && targets
                        .iter()
                        .all(|t| t["relationship"] == "source-is-broader-than-target")
                {
                    return Err(format!(
                        "`{code}` has only narrower targets (source-is-broader-than-target)"
                    ));
                }
                return Err(format!("`{code}` has no usable translation"));
            };
            if accepted.next().is_some() {
                return Err(format!("`{code}` has several translations"));
            }
            return Ok(Some(Translation {
                system: target_system(),
                code: target["code"].as_str().map(str::to_owned),
                display: target["display"].as_str().map(str::to_owned),
            }));
        }
        let unmapped = &group["unmapped"];
        match unmapped["mode"].as_str() {
            Some("use-source-code" | "provided") => {
                return Ok(Some(Translation {
                    system: target_system(),
                    code: Some(code.to_owned()),
                    display: None,
                }));
            }
            Some("fixed") => {
                return Ok(Some(Translation {
                    system: target_system(),
                    code: unmapped["code"].as_str().map(str::to_owned),
                    display: unmapped["display"].as_str().map(str::to_owned),
                }));
            }
            _ => {}
        }
    }
    Ok(None)
}

/// A target the reference engine translates to: an R5 relationship of `related-to`,
/// `equivalent` or `source-is-narrower-than-target`, the R4 equivalences that convert to those,
/// or no relationship at all.
fn usable(target: &Value) -> bool {
    match (
        target["relationship"].as_str(),
        target["equivalence"].as_str(),
    ) {
        (Some(relationship), _) => matches!(
            relationship,
            "related-to" | "equivalent" | "source-is-narrower-than-target"
        ),
        (None, Some(equivalence)) => matches!(
            equivalence,
            "relatedto" | "inexact" | "equivalent" | "equal" | "wider" | "specializes"
        ),
        (None, None) => true,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn concept_map() -> Value {
        json!({
            "resourceType": "ConceptMap",
            "url": "http://example.org/ConceptMap/new",
            "version": "1.0",
            "relatedArtifact": [{ "type": "predecessor", "resource": "http://example.org/ConceptMap/old" }],
            "group": [{
                "source": "http://example.org/a|4.0.1",
                "target": "http://example.org/b",
                "element": [
                    { "code": "x", "target": [{ "code": "X", "display": "Ex", "relationship": "equivalent" }] },
                    { "code": "y", "target": [{ "code": "Y", "relationship": "not-related-to" }] },
                    { "code": "z", "target": [{ "code": "Z", "equivalence": "wider" }] }
                ],
                "unmapped": { "mode": "fixed", "code": "UNK" }
            }]
        })
    }

    fn large_group(system: &str, suffix: &str) -> Value {
        let mut elements: Vec<_> = (0..160)
            .map(|i| json!({"code":i.to_string(), "target":[{"code":format!("{suffix}{i}")}]}))
            .collect();
        elements[25] = json!({"code":"25", "noMap":true});
        elements[26] = json!({"code":"26", "target":[{"code":"x"},{"code":"y"}]});
        elements[27] = json!({"code":"27", "target":[{"relationship":"not-related-to"}]});
        elements[28] = json!({"display":"no code"});
        elements.push(json!({"code":"42", "target":[{"code":"duplicate"}]}));
        json!({"source":system,"target":"out|1","element":elements})
    }

    #[test]
    fn indexed_groups_match_linear_lookup_for_hits_misses_and_errors() {
        let mut fallback = large_group("b", "second");
        fallback["unmapped"] = json!({"mode":"fixed","code":"other"});
        let map = Arc::new(json!({"group":[large_group("a", "first"), fallback]}));
        let indexes = CodeIndexes::default();
        for _ in 0..12 {
            assert_eq!(
                indexes.resolved(&map, None, "missing"),
                translate(&map, None, "missing")
            );
        }
        assert!(
            indexes
                .0
                .lock()
                .unwrap()
                .iter()
                .all(|g| g.positions.is_some())
        );
        for system in [None, Some("a|5"), Some("b"), Some("missing")] {
            for n in 0..165 {
                let code = n.to_string();
                assert_eq!(
                    indexes.resolved(&map, system, &code),
                    translate(&map, system, &code),
                    "{system:?} {code}"
                );
            }
        }
    }

    #[test]
    fn identical_urls_and_contained_slots_do_not_share_positions() {
        let first = json!({"url":"same","group":[large_group("a","first")]});
        let mut second = json!({"url":"same","group":[large_group("a","second")]});
        second["group"][0]["element"]
            .as_array_mut()
            .unwrap()
            .reverse();
        let owner = Arc::new(StructureMap {
            contained: vec![first.clone(), second.clone()],
            ..Default::default()
        });
        let embedded = CodeIndexes::default();
        for _ in 0..12 {
            for slot in 0..2 {
                assert_eq!(embedded.contained(&owner, slot, None, "missing"), Ok(None));
            }
        }
        for slot in 0..2 {
            assert_eq!(
                embedded.contained(&owner, slot, None, "42"),
                translate(&owner.contained[slot], None, "42")
            );
        }
        let resolved = CodeIndexes::default();
        let mut map = Arc::new(first);
        for _ in 0..12 {
            assert_eq!(resolved.resolved(&map, None, "missing"), Ok(None));
        }
        let old = Arc::downgrade(&map);
        *Arc::make_mut(&mut map) = second;
        assert!(old.upgrade().is_none());
        assert_eq!(
            resolved.resolved(&map, None, "42"),
            translate(&map, None, "42")
        );
    }

    #[test]
    fn indexes_are_bounded_and_do_not_hold_maps_or_block_on_contention() {
        let indexes = CodeIndexes::default();
        let tiny = Arc::new(concept_map());
        indexes.resolved(&tiny, None, "x").unwrap();
        assert!(indexes.0.lock().unwrap().is_empty());
        for _ in 0..12 {
            let map = Arc::new(json!({"group":[large_group("a","one")]}));
            for _ in 0..20 {
                indexes.resolved(&map, None, "0").unwrap();
            }
            let held = indexes.0.lock().unwrap();
            assert_eq!(
                indexes.resolved(&map, None, "42"),
                translate(&map, None, "42")
            );
            assert!(held.iter().all(|g| g.positions.is_none()));
        }
        let held = indexes.0.lock().unwrap();
        assert_eq!(held.len(), 8);
        assert!(held.iter().all(|g| g.owner.upgrade().is_none()));
    }

    #[test]
    fn equal_hashes_still_require_exact_codes_in_original_order() {
        let elements = [
            json!({"code":"different"}),
            json!({"code":"wanted"}),
            json!({"code":"wanted"}),
        ];
        let mut positions = Positions::new(&elements);
        let hash = positions.hasher.hash_one("wanted");
        positions.entries = vec![(hash, 0), (hash, 1), (hash, 2)];
        assert_eq!(positions.get(&elements, "wanted"), Some(1));
        positions.entries.truncate(1);
        assert_eq!(positions.get(&elements, "wanted"), None);
    }

    #[test]
    fn explicit_no_map_and_narrower_targets_are_not_fallbacks() {
        let mut map = concept_map();
        map["group"][0]["element"] = json!([
            {"code":"none","noMap":true},
            {"code":"finished","target":[
                {"code":"completed","relationship":"source-is-broader-than-target"},
                {"code":"discharged","relationship":"source-is-broader-than-target"}
            ]},
            {"code":"mixed","target":[
                {"code":"ignore","relationship":"not-related-to"},
                {"code":"ok","relationship":"equivalent"}
            ]},
            {"code":"ambiguous","target":[{"code":"one"},{"code":"two"}]}
        ]);
        for (code, detail) in [
            ("none", "noMap = true"),
            ("finished", "source-is-broader-than-target"),
            ("ambiguous", "several translations"),
        ] {
            let error = translate(&map, None, code).unwrap_err();
            assert!(error.contains(code) && error.contains(detail), "{error}");
        }
        let mixed = translate(&map, None, "mixed").unwrap().unwrap();
        assert_eq!(mixed.code.as_deref(), Some("ok"));
        assert_eq!(mixed.display, None);
        assert_eq!(
            translate(&map, None, "missing")
                .unwrap()
                .unwrap()
                .code
                .as_deref(),
            Some("UNK")
        );
    }

    #[test]
    fn versioned_systems_keep_first_matching_element_and_group_order() {
        let map = json!({"group":[
            {"source":"other","target":"wrong","unmapped":{"mode":"provided"}},
            {"source":"a|1","target":"b|2","element":[
                {"code":"x","target":[{"code":"first"}]},
                {"code":"x","target":[{"code":"second"}]}
            ]},
            {"source":"a","target":"later|3","unmapped":{"mode":"use-source-code"}}
        ]});
        let x = translate(&map, Some("a|4"), "x").unwrap().unwrap();
        assert_eq!(x.code.as_deref(), Some("first"));
        assert_eq!(x.system.as_deref(), Some("b"));
        let y = translate(&map, Some("a"), "y").unwrap().unwrap();
        assert_eq!(y.system.as_deref(), Some("later"));
        assert_eq!(y.code.as_deref(), Some("y"));
        assert_eq!(translate(&map, Some("unrelated"), "x"), Ok(None));
    }

    #[test]
    fn finds_maps_by_url_version_and_predecessor() {
        let mut set = ConceptMapSet::new();
        assert!(set.add(concept_map()));
        assert!(!set.add(json!({ "resourceType": "ValueSet", "url": "http://example.org/vs" })));
        for url in [
            "http://example.org/ConceptMap/new",
            "http://example.org/ConceptMap/new|1.0",
            "http://example.org/ConceptMap/new|2.0",
            "http://example.org/ConceptMap/old",
        ] {
            assert!(set.resolve(url).is_some(), "{url}");
        }
    }

    #[test]
    fn translates_codes() {
        let map = concept_map();
        let x = translate(&map, Some("http://example.org/a"), "x")
            .unwrap()
            .unwrap();
        assert_eq!(x.code.as_deref(), Some("X"));
        assert_eq!(x.system.as_deref(), Some("http://example.org/b"));
        assert_eq!(x.display.as_deref(), Some("Ex"));
        assert_eq!(
            translate(&map, None, "z").unwrap().unwrap().code.as_deref(),
            Some("Z")
        );
        // The code is mapped, but only to an unrelated concept.
        assert!(translate(&map, None, "y").is_err());
        // An unmapped code takes the group's unmapped rule.
        assert_eq!(
            translate(&map, None, "q").unwrap().unwrap().code.as_deref(),
            Some("UNK")
        );
        assert_eq!(translate(&map, Some("http://other.org"), "x"), Ok(None));
    }
}
