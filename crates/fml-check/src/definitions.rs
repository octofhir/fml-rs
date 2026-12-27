//! The structure definitions a map is checked against.
//!
//! A deliberately small model: what the checker needs to follow element paths and compare types.
//! [`Definitions`] supplies structures by canonical URL; the `fhirschema` feature provides the core
//! FHIR releases, and anything else (logical models, profiles from packages) can be added by
//! implementing the trait.

use std::collections::BTreeMap;
use std::sync::Arc;

/// Supplies structure definitions by canonical URL.
pub trait Definitions {
    /// The structure at `url`, such as `http://hl7.org/fhir/StructureDefinition/Patient` or a
    /// version-specific `http://hl7.org/fhir/4.0/StructureDefinition/Patient`. A `|version`
    /// suffix may be present.
    fn structure(&self, url: &str) -> Option<Arc<Structure>>;

    /// Whether `url` belongs to a set of definitions this provider covers. When it does and
    /// [`structure`](Self::structure) finds nothing, the structure does not exist; otherwise the
    /// checker cannot tell and stays silent.
    fn covers(&self, url: &str) -> bool {
        let _ = url;
        false
    }

    /// The templates through which the profile at `url` applies, for models that apply profiles
    /// by template id (`type-profile-style` = `cda`): a value conforms when one of its
    /// `templateId`s matches one of these. Empty for any other structure.
    fn templates(&self, url: &str) -> Vec<TemplateId> {
        let _ = url;
        Vec::new()
    }
}

/// A template identifier: the `root` and `extension` of an `II`, as a profile's
/// `urn:hl7ii:root:extension` identifier gives them.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TemplateId {
    pub root: String,
    pub extension: Option<String>,
}

impl TemplateId {
    /// Reads `urn:hl7ii:root:extension`, `urn:hl7ii:root` or `urn:oid:root`.
    pub fn parse(identifier: &str) -> Option<TemplateId> {
        if let Some(rest) = identifier.strip_prefix("urn:hl7ii:") {
            let (root, extension) = match rest.split_once(':') {
                Some((root, extension)) => (root, Some(extension.to_owned())),
                None => (rest, None),
            };
            return (!root.is_empty()).then(|| TemplateId {
                root: root.to_owned(),
                extension,
            });
        }
        let root = identifier.strip_prefix("urn:oid:")?;
        (!root.is_empty()).then(|| TemplateId {
            root: root.to_owned(),
            extension: None,
        })
    }

    /// Whether an instance's `templateId` with this `root` and `extension` is this template. A
    /// template without an extension matches its root whatever the extension.
    pub fn matches(&self, root: &str, extension: Option<&str>) -> bool {
        self.root == root
            && match &self.extension {
                Some(wanted) => extension == Some(wanted.as_str()),
                None => true,
            }
    }
}

/// No definitions: only checks that need none (variables, groups, transforms) run.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoDefinitions;

impl Definitions for NoDefinitions {
    fn structure(&self, _url: &str) -> Option<Arc<Structure>> {
        None
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    PrimitiveType,
    ComplexType,
    Resource,
    Logical,
}

/// A resource, data type or logical model.
#[derive(Debug, Clone, PartialEq)]
pub struct Structure {
    pub url: String,
    pub name: String,
    /// The type it defines, such as `Patient`.
    pub type_name: String,
    pub kind: Kind,
    pub is_abstract: bool,
    /// Canonical URL of the base structure.
    pub base: Option<String>,
    /// Top-level elements defined here, not inherited ones.
    pub elements: BTreeMap<String, Element>,
}

/// An element of a structure.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Element {
    /// Type codes or URLs. Several for a choice element (`value[x]`).
    pub types: Vec<String>,
    /// For a choice element, the concrete element names (`valueString`, …).
    pub choices: Vec<String>,
    /// Repeats (`max` > 1).
    pub array: bool,
    /// Inline child elements of a backbone element, shared so an element is cheap to copy.
    pub children: Arc<BTreeMap<String, Element>>,
    /// A content reference to another element: structure URL and element path.
    pub content_reference: Option<(String, Vec<String>)>,
    /// For a concrete choice element (`valueString`), the choice it belongs to (`value`).
    pub choice_of: Option<String>,
    /// Position in the structure's element order, for writing elements in definition order.
    pub index: Option<usize>,
}

impl Element {
    pub fn is_choice(&self) -> bool {
        !self.choices.is_empty() || self.types.len() > 1
    }

    /// An element of a logical model with several types and no `[x]`: it keeps its name, and
    /// each value says its type (in XML with `xsi:type`).
    pub fn is_polymorphic(&self) -> bool {
        self.choices.is_empty() && self.types.len() > 1
    }
}

/// Canonical URL of type `code` as used inside the structure at `context_url`: type codes resolve
/// in the same FHIR release as the structure that uses them, so inside a version-specific core
/// structure (`http://hl7.org/fhir/4.0/StructureDefinition/Patient`) `HumanName` is the 4.0 one.
/// Anywhere else, profiles included, type codes are the core types.
pub fn type_url(code: &str, context_url: &str) -> String {
    if code.contains("://") || code.starts_with("urn:") {
        return code.to_owned();
    }
    let prefix = versioned_core(context_url).unwrap_or("http://hl7.org/fhir");
    [prefix, "/StructureDefinition/", code].concat()
}

/// `http://hl7.org/fhir/4.0` for a structure URL of a version-specific core release.
pub fn versioned_core(url: &str) -> Option<&str> {
    const CORE: &str = "http://hl7.org/fhir/";
    // Only the first path segment can be the release. A canonical
    // |version suffix after the structure name cannot affect it.
    let (version, rest) = url.strip_prefix(CORE)?.split_once('/')?;
    let is_version = rest.starts_with("StructureDefinition/")
        && !version.is_empty()
        && version.bytes().all(|b| b.is_ascii_digit() || b == b'.');
    is_version.then(|| &url[..CORE.len() + version.len()])
}

/// FHIR primitive type codes that are also FHIRPath System types under another name.
pub fn same_primitive(a: &str, b: &str) -> bool {
    fn system(code: &str) -> &str {
        match code {
            "String" | "string" | "code" | "id" | "markdown" | "uri" | "url" | "canonical"
            | "oid" | "uuid" | "base64Binary" | "xhtml" => "String",
            "Integer" | "integer" | "positiveInt" | "unsignedInt" => "Integer",
            "Integer64" | "integer64" => "Long",
            "Decimal" | "decimal" => "Decimal",
            "Boolean" | "boolean" => "Boolean",
            "Date" | "date" => "Date",
            "DateTime" | "dateTime" | "instant" => "DateTime",
            "Time" | "time" => "Time",
            other => other,
        }
    }
    system(a) == system(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versioned_core_only_accepts_an_immediate_release() {
        let prefix = "http://hl7.org/fhir/";
        for tail in [
            "StructureDefinition/4.0",
            "4.0/other/StructureDefinition/Patient",
            "4.0/StructureDefinitionExtra/Patient",
            "4.0|5.0/StructureDefinition/Patient",
            "us/core/StructureDefinition/Patient",
            "/StructureDefinition/Patient",
        ] {
            assert_eq!(versioned_core(&format!("{prefix}{tail}")), None, "{tail}");
        }
        let url = "http://hl7.org/fhir/4.3/StructureDefinition/Patient|4.3.0";
        assert_eq!(versioned_core(url), Some("http://hl7.org/fhir/4.3"));
    }

    #[test]
    fn primitive_equivalence_preserves_system_aliases_and_unknown_names() {
        for (a, b) in [
            ("id", "String"),
            ("positiveInt", "Integer"),
            ("integer64", "Long"),
            ("instant", "dateTime"),
            ("Custom", "Custom"),
        ] {
            assert!(same_primitive(a, b));
            assert!(same_primitive(b, a));
        }
        assert!(!same_primitive("integer", "integer64"));
        assert!(!same_primitive("Custom", "custom"));
    }

    #[test]
    fn type_codes_resolve_in_the_release_of_the_structure() {
        let core = "http://hl7.org/fhir/StructureDefinition/HumanName";
        assert_eq!(
            type_url(
                "HumanName",
                "http://hl7.org/fhir/StructureDefinition/Patient"
            ),
            core
        );
        assert_eq!(
            type_url(
                "HumanName",
                "http://hl7.org/fhir/4.0/StructureDefinition/Patient|4.0.1"
            ),
            "http://hl7.org/fhir/4.0/StructureDefinition/HumanName"
        );
        // Profiles in hl7.org/fhir packages use the core types.
        assert_eq!(
            type_url(
                "HumanName",
                "http://hl7.org/fhir/us/core/StructureDefinition/us-core-patient"
            ),
            core
        );
        assert_eq!(
            type_url("HumanName", "http://example.org/StructureDefinition/P"),
            core
        );
        assert_eq!(
            type_url("http://example.org/T", core),
            "http://example.org/T"
        );
    }
}
