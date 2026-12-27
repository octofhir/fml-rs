//! The values a map works on: source and target content as one tree of typed nodes.
//!
//! Variables point at nodes, so a target created by one rule and filled by the next is the same
//! node. Each node knows its FHIR type where the definitions tell it, which the engine needs for
//! type filters (`src.value : string`), choice elements (`value` holding a Reference is written as
//! `valueReference`), repeating elements, and default groups chosen by type.

use fml_check::{Lookup, Type, Types};
use std::borrow::Cow;

/// The property of a value in JSON that names its type, for elements of logical models whose
/// values say their type (`xsi:type` in XML).
pub const TYPE_KEY: &str = "@type";
use serde_json::{Map, Value};

/// A node in the [`Tree`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct NodeId(usize);

#[derive(Debug, Clone)]
struct Node {
    ty: Type,
    /// The FHIR type when no definition is known for it (a FHIRPath result, for example).
    type_name: Option<String>,
    /// A resource: written with `resourceType`.
    resource: bool,
    data: Data,
}

#[derive(Debug, Clone)]
enum Data {
    /// A primitive value (`Null` until it is assigned), and its element's `id` and `extension`,
    /// which FHIR JSON writes as the `_name` sibling.
    Primitive(Value, Vec<Property>),
    Complex(Vec<Property>),
}

#[derive(Debug, Clone)]
struct Property {
    /// The element name; for a choice, without the type suffix (`value`).
    name: String,
    choice: bool,
    /// A logical model's element with several types and no `[x]`: written under its name, each
    /// value naming its type in `@type`.
    typed: bool,
    /// The element's own type, when it has one: a value of another type (a subtype) names it.
    declared: Type,
    many: bool,
    /// Position in the definition, for writing elements in order.
    index: Option<usize>,
    values: Children,
}

/// Keep the common singleton inline, independently of FHIR cardinality.
/// Empty arrays and genuinely repeating fields use a vector.
#[derive(Debug, Clone)]
enum Children {
    One(NodeId),
    Many(Vec<NodeId>),
}

impl Children {
    fn load(values: &[Value], mut load: impl FnMut(&Value) -> NodeId) -> Self {
        match values {
            [only] => Self::One(load(only)),
            _ => Self::Many(values.iter().map(load).collect()),
        }
    }

    fn push(&mut self, child: NodeId) {
        match self {
            Self::One(first) => *self = Self::Many(vec![*first, child]),
            Self::Many(values) => values.push(child),
        }
    }

    fn as_mut_slice(&mut self) -> &mut [NodeId] {
        match self {
            Self::One(value) => std::slice::from_mut(value),
            Self::Many(values) => values,
        }
    }
}

impl std::ops::Deref for Children {
    type Target = [NodeId];

    fn deref(&self) -> &Self::Target {
        match self {
            Self::One(value) => std::slice::from_ref(value),
            Self::Many(values) => values,
        }
    }
}

/// An element of a node, as the definitions describe it.
/// Writes borrow the field name until a new property needs to own it.
struct Slot<N = String> {
    name: N,
    choice: bool,
    typed: bool,
    many: bool,
    index: Option<usize>,
    /// The element's type when it has a single one.
    ty: Type,
}

#[derive(Debug, Default, Clone)]
pub struct Tree {
    nodes: Vec<Node>,
    /// Where each node of the input is in it, as a FHIRPath (`Patient.name[0].given[1]`); only
    /// when [`record_paths`](Self::record_paths) was called.
    paths: std::collections::HashMap<NodeId, String>,
}

impl Tree {
    /// Records the location of every node under `root` (the input), starting with `root_name`
    /// (`Patient`): repeating elements get an index, choices their base name (`value`).
    pub fn record_paths(&mut self, root: NodeId, root_name: &str) {
        let mut pending = vec![(root, root_name.to_owned())];
        while let Some((node, path)) = pending.pop() {
            for property in self.properties(node) {
                for (index, &child) in property.values.iter().enumerate() {
                    let child_path = if property.many {
                        format!("{path}.{}[{index}]", property.name)
                    } else {
                        format!("{path}.{}", property.name)
                    };
                    pending.push((child, child_path));
                }
            }
            self.paths.insert(node, path);
        }
    }

    /// The location of an input node, if [`record_paths`](Self::record_paths) saw it.
    pub fn path(&self, id: NodeId) -> Option<&str> {
        self.paths.get(&id).map(String::as_str)
    }

    /// The number of nodes created.
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    fn push(&mut self, node: Node) -> NodeId {
        self.nodes.push(node);
        NodeId(self.nodes.len() - 1)
    }

    /// An empty node of a type: complex, or primitive when the type is a primitive.
    pub fn create(&mut self, ty: Type, type_name: Option<String>) -> NodeId {
        let data = if ty.is_primitive() {
            Data::Primitive(Value::Null, Vec::new())
        } else {
            Data::Complex(Vec::new())
        };
        self.push(Node {
            resource: ty.is_resource(),
            ty,
            type_name,
            data,
        })
    }

    /// A primitive node holding `value`.
    pub fn primitive(&mut self, value: Value, ty: Type, type_name: Option<String>) -> NodeId {
        self.push(Node {
            ty,
            type_name,
            resource: false,
            data: Data::Primitive(value, Vec::new()),
        })
    }

    pub fn fhir_type(&self, id: NodeId) -> Option<String> {
        let node = &self.nodes[id.0];
        node.ty.fhir_type().or_else(|| node.type_name.clone())
    }

    pub fn ty(&self, id: NodeId) -> &Type {
        &self.nodes[id.0].ty
    }

    pub fn is_primitive(&self, id: NodeId) -> bool {
        matches!(self.nodes[id.0].data, Data::Primitive(..))
    }

    /// The primitive value of a node, `None` for complex nodes.
    pub fn value(&self, id: NodeId) -> Option<&Value> {
        match &self.nodes[id.0].data {
            Data::Primitive(value, _) => Some(value),
            Data::Complex(_) => None,
        }
    }

    /// The primitive value as text, as FHIRPath's string conversion gives it.
    pub fn text(&self, id: NodeId) -> Option<String> {
        match self.value(id)? {
            Value::String(s) => Some(s.clone()),
            Value::Null => None,
            other => Some(other.to_string()),
        }
    }

    // ---- Loading ----------------------------------------------------------------------------

    /// Loads JSON as a node of type `ty`; nested elements get the types the definitions give.
    pub fn load(&mut self, json: &Value, ty: Type, types: &Types<'_>) -> NodeId {
        // `resourceType` marks a resource, unless the type has an element of that name
        // (ExampleScenario.instance.resourceType names the type of a resource it talks about).
        let marks_resource = json.get("resourceType").is_some()
            && !matches!(types.lookup(&ty, "resourceType"), Lookup::Found(_));
        if !marks_resource && json.is_object() {
            return self.load_object(json, ty, None, types);
        }
        let ty = match (&ty, json.get("resourceType").and_then(Value::as_str)) {
            // A resource in a `Resource`-typed element, or a top-level input: its own type.
            (_, Some(resource_type)) if ty.fhir_type().as_deref() != Some(resource_type) => {
                let context = ty
                    .structure()
                    .map(|s| s.url.clone())
                    .unwrap_or_else(|| "http://hl7.org/fhir/StructureDefinition/".to_owned());
                match types.structure(&fml_check::definitions::type_url(resource_type, &context)) {
                    Type::Unknown => ty,
                    known => known,
                }
            }
            _ => ty,
        };
        let type_name = json
            .get("resourceType")
            .and_then(Value::as_str)
            .map(str::to_owned);
        if !json.is_object() {
            return self.primitive(json.clone(), ty, type_name);
        }
        self.load_object(json, ty, type_name, types)
    }

    /// Loads a JSON object; `resource_type` is set when it is a resource.
    fn load_object(
        &mut self,
        json: &Value,
        ty: Type,
        resource_type: Option<String>,
        types: &Types<'_>,
    ) -> NodeId {
        let Value::Object(object) = json else {
            return self.primitive(json.clone(), ty, None);
        };
        let is_resource = resource_type.is_some();
        let id = self.push(Node {
            resource: is_resource || ty.is_resource(),
            ty: ty.clone(),
            type_name: resource_type,
            data: Data::Complex(Vec::with_capacity(object.len())),
        });
        self.load_properties(id, object, &ty, is_resource, types);
        id
    }

    fn load_properties(
        &mut self,
        id: NodeId,
        object: &Map<String, Value>,
        ty: &Type,
        is_resource: bool,
        types: &Types<'_>,
    ) {
        // A single shadow can be matched by its borrowed name. For multiple
        // shadows, reuse a single lookup buffer instead of scanning per field.
        let mut shadows = object
            .iter()
            .filter_map(|(name, value)| name.strip_prefix('_').map(|base| (base, value)));
        let first_shadow = shadows.next();
        let multiple_shadows = shadows.next().is_some();
        let mut shadow = String::new();
        for (key, value) in object {
            if key == TYPE_KEY {
                continue;
            }
            if (is_resource && key == "resourceType")
                || (key.starts_with('_') && object.contains_key(&key[1..]))
            {
                continue;
            }
            // `_name` without `name`: a primitive that has only an id or extensions.
            if let Some(base) = key.strip_prefix('_') {
                let (slot, child_ty, _) = self.slot_for_key(ty, base, types);
                let children = Children::load(items(value), |element| {
                    let child = self.primitive(Value::Null, child_ty.clone(), None);
                    self.load_primitive_element(child, element, types);
                    child
                });
                let many = slot.many || value.is_array();
                self.properties_mut(id).push(Property {
                    name: slot.name,
                    choice: slot.choice,
                    typed: slot.typed,
                    declared: slot.ty,
                    many,
                    index: slot.index,
                    values: children,
                });
                continue;
            }
            let (slot, child_ty, element) = self.slot_for_key(ty, key, types);
            let children = Children::load(items(value), |item| {
                // A value that names its type (`@type`) has that type.
                let item_ty = match (item.get(TYPE_KEY).and_then(Value::as_str), &element) {
                    (Some(name), Some(element)) => match types.named_type(element, name) {
                        Type::Unknown => child_ty.clone(),
                        named => named,
                    },
                    _ => child_ty.clone(),
                };
                self.load(item, item_ty, types)
            });
            // The primitives' `id` and `extension`, from the `_name` sibling.
            let metadata = if multiple_shadows {
                shadow.clear();
                shadow.push('_');
                shadow.push_str(key);
                object.get(&shadow)
            } else {
                first_shadow.and_then(|(base, elements)| (base == key).then_some(elements))
            };
            if let Some(elements) = metadata {
                for (&child, element) in children.iter().zip(items(elements)) {
                    self.load_primitive_element(child, element, types);
                }
            }
            let many = slot.many || value.is_array();
            self.properties_mut(id).push(Property {
                name: slot.name,
                choice: slot.choice,
                typed: slot.typed,
                declared: slot.ty,
                many,
                index: slot.index,
                values: children,
            });
        }
    }

    /// Loads a primitive's `_name` object (`id`, `extension`) into the primitive node.
    fn load_primitive_element(&mut self, primitive: NodeId, element: &Value, types: &Types<'_>) {
        let Value::Object(object) = element else {
            return;
        };
        if !self.is_primitive(primitive) {
            return;
        }
        let ty = self.ty(primitive).clone();
        // Shadow objects are properties of the primitive itself. Only a
        // resource-shaped input needs normal resource type resolution.
        if object.contains_key("resourceType") {
            let holder = self.load(element, ty, types);
            let properties = std::mem::take(self.properties_mut(holder));
            *self.properties_mut(primitive) = properties;
        } else {
            self.properties_mut(primitive).reserve_exact(object.len());
            self.load_properties(primitive, object, &ty, false, types);
        }
    }

    /// The element a JSON key holds: `valueString` is the choice `value` with type `string`.
    fn slot_for_key(
        &self,
        ty: &Type,
        key: &str,
        types: &Types<'_>,
    ) -> (Slot, Type, Option<fml_check::ElementRef>) {
        if let Lookup::Found(found) = types.lookup(ty, key) {
            if let Some(base) = &found.element.choice_of {
                let base_slot = match types.lookup(ty, base) {
                    Lookup::Found(base_found) => element_order(ty, &base_found, types),
                    _ => element_order(ty, &found, types),
                };
                let child = types.element_type(&found, None);
                return (
                    Slot {
                        name: base.clone(),
                        choice: true,
                        typed: false,
                        many: false,
                        index: base_slot,
                        ty: child.clone(),
                    },
                    child,
                    Some(*found),
                );
            }
            let child = types.element_type(&found, None);
            return (
                Slot {
                    name: key.to_owned(),
                    choice: !found.element.choices.is_empty(),
                    typed: found.element.is_polymorphic(),
                    many: found.element.array,
                    index: element_order(ty, &found, types),
                    ty: child.clone(),
                },
                child,
                Some(*found),
            );
        }
        (
            Slot {
                name: key.to_owned(),
                choice: false,
                typed: false,
                many: false,
                index: None,
                ty: Type::Unknown,
            },
            Type::Unknown,
            None,
        )
    }

    // ---- Navigation -------------------------------------------------------------------------

    /// The elements of a node; for a primitive, those of its element (`id`, `extension`).
    fn properties(&self, id: NodeId) -> &[Property] {
        match &self.nodes[id.0].data {
            Data::Complex(properties) | Data::Primitive(_, properties) => properties,
        }
    }

    fn properties_mut(&mut self, id: NodeId) -> &mut Vec<Property> {
        match &mut self.nodes[id.0].data {
            Data::Complex(properties) | Data::Primitive(_, properties) => properties,
        }
    }

    /// The children named `name`. A choice is found by its name (`value`) or by the name with
    /// the type (`valueString`). A primitive's `value` is the primitive itself.
    pub fn children(&self, id: NodeId, name: &str) -> Cow<'_, [NodeId]> {
        if name == "value" && self.is_primitive(id) {
            return Cow::Owned(vec![id]);
        }
        // An exact name usually matches a single stored slice. Combining
        // multiple properties or selecting typed choices may require ownership.
        let mut out: Cow<'_, [NodeId]> = Cow::Borrowed(&[]);
        for property in self.properties(id) {
            if property.name == name {
                if out.is_empty() {
                    out = Cow::Borrowed(&property.values);
                } else {
                    out.to_mut().extend_from_slice(&property.values);
                }
            } else if property.choice && name.starts_with(&property.name) {
                for &value in property.values.iter() {
                    let suffix = &name[property.name.len()..];
                    if self
                        .fhir_type(value)
                        .is_some_and(|t| capitalize(&t) == suffix)
                    {
                        out.to_mut().push(value);
                    }
                }
            }
        }
        out
    }

    // ---- Writing ----------------------------------------------------------------------------

    /// The element `name` of `id`, as the definitions describe it.
    fn slot<'n>(
        &self,
        id: NodeId,
        name: &'n str,
        types: &Types<'_>,
    ) -> Result<Slot<&'n str>, String> {
        let ty = self.ty(id);
        match types.lookup(ty, name) {
            Lookup::Found(found) => Ok(Slot {
                name,
                choice: !found.element.choices.is_empty(),
                typed: found.element.is_polymorphic(),
                many: found.element.array,
                index: element_order(ty, &found, types),
                ty: types.element_type(&found, None),
            }),
            Lookup::Missing => Err(format!("`{}` has no element `{name}`", ty.display())),
            Lookup::Unknown => {
                // No definition: keep what is there. An element already holding several values
                // repeats.
                let existing = self.properties(id).iter().find(|p| p.name == name);
                Ok(Slot {
                    name,
                    choice: false,
                    typed: false,
                    many: existing.is_some_and(|p| p.many),
                    index: None,
                    ty: Type::Unknown,
                })
            }
        }
    }

    /// The target element `name` of `id` to write into: a new value for a repeating element, the
    /// existing (or a new) value for a single one.
    pub fn make_property(
        &mut self,
        id: NodeId,
        name: &str,
        types: &Types<'_>,
    ) -> Result<NodeId, String> {
        if self.is_primitive(id) && name == "value" {
            return Ok(id);
        }
        let slot = self.slot(id, name, types)?;
        if slot.choice || slot.typed {
            return Err(format!(
                "`{}.{name}` can have several types; give the type with a transform such as create('Type')",
                self.ty(id).display()
            ));
        }
        if !slot.many
            && let Some(existing) = self
                .properties(id)
                .iter()
                .find(|p| p.name == name)
                .and_then(|p| p.values.first().copied())
        {
            return Ok(existing);
        }
        let child = self.create(slot.ty.clone(), None);
        self.attach(id, slot, child);
        Ok(child)
    }

    /// Sets the element `name` of `id` to `value`: appended to a repeating element, replacing a
    /// single one. A primitive value takes the element's type.
    pub fn set_property(
        &mut self,
        id: NodeId,
        name: &str,
        value: NodeId,
        types: &Types<'_>,
    ) -> Result<(), String> {
        // A primitive's `value` is the primitive itself.
        if self.is_primitive(id) && name == "value" {
            let assigned = self.value(value).cloned().unwrap_or(Value::Null);
            if let Data::Primitive(current, _) = &mut self.nodes[id.0].data {
                *current = assigned;
            }
            return Ok(());
        }
        let slot = self.slot(id, name, types)?;
        if (slot.choice || slot.typed) && self.fhir_type(value).is_none() {
            return Err(format!(
                "cannot tell which type of `{}.{name}` the value has",
                self.ty(id).display()
            ));
        }
        if !slot.choice && self.is_primitive(value) && !matches!(slot.ty, Type::Unknown) {
            self.nodes[value.0].ty = slot.ty.clone();
        }
        if !slot.many {
            self.properties_mut(id).retain(|p| p.name != name);
        }
        self.attach(id, slot, value);
        Ok(())
    }

    fn attach(&mut self, id: NodeId, slot: Slot<&str>, child: NodeId) {
        let properties = self.properties_mut(id);
        match properties.iter_mut().find(|p| p.name == slot.name) {
            Some(property) => property.values.push(child),
            None => properties.push(Property {
                declared: slot.ty,
                name: slot.name.to_owned(),
                choice: slot.choice,
                typed: slot.typed,
                many: slot.many,
                index: slot.index,
                values: Children::One(child),
            }),
        }
    }

    /// Moves `value` within the repeating element `name` of `id`: to `index`, or to the end.
    pub fn move_value(&mut self, id: NodeId, name: &str, value: NodeId, index: Option<usize>) {
        let Some(property) = self
            .properties_mut(id)
            .iter_mut()
            .find(|p| p.name == name && p.many)
        else {
            return;
        };
        let Children::Many(values) = &mut property.values else {
            return;
        };
        let Some(at) = values.iter().position(|&v| v == value) else {
            return;
        };
        values.remove(at);
        let index = index.map_or(values.len(), |i| i.min(values.len()));
        values.insert(index, value);
    }

    /// Copies the content of `from` into `to`, as when a value is assigned to an existing target.
    pub fn assign(&mut self, to: NodeId, from: NodeId) {
        let node = self.copy_node(from);
        let target = &mut self.nodes[to.0];
        target.data = node.data;
        if matches!(target.ty, Type::Unknown) {
            target.ty = node.ty;
            target.type_name = node.type_name;
        }
    }

    /// A copy of the subtree at `id`.
    pub fn deep_copy(&mut self, id: NodeId) -> NodeId {
        let node = self.copy_node(id);
        self.push(node)
    }

    // An assignment already has a destination, so only the descendants
    // need new IDs in the tree.
    fn copy_node(&mut self, id: NodeId) -> Node {
        let mut node = self.nodes[id.0].clone();
        let properties = match &mut node.data {
            Data::Primitive(_, properties) | Data::Complex(properties) => properties,
        };
        for property in properties {
            for child in property.values.as_mut_slice() {
                *child = self.deep_copy(*child);
            }
        }
        node
    }

    /// Sets a primitive child, such as a resource's `id`.
    pub fn set_text(
        &mut self,
        id: NodeId,
        name: &str,
        text: &str,
        types: &Types<'_>,
    ) -> Result<(), String> {
        let value = self.primitive(
            Value::String(text.to_owned()),
            Type::Unknown,
            Some("string".to_owned()),
        );
        self.set_property(id, name, value, types)
    }

    /// The nodes reachable from `root`, `root` included.
    pub fn reachable(&self, root: NodeId) -> std::collections::HashSet<NodeId> {
        let mut seen = std::collections::HashSet::new();
        let mut stack = vec![root];
        while let Some(node) = stack.pop() {
            if seen.insert(node) {
                for property in self.properties(node) {
                    stack.extend_from_slice(&property.values);
                }
            }
        }
        seen
    }

    // ---- Output -----------------------------------------------------------------------------

    /// The node as FHIR JSON, elements in definition order.
    pub fn to_json(&self, id: NodeId) -> Value {
        let node = &self.nodes[id.0];
        match &node.data {
            Data::Primitive(value, _) => value.clone(),
            Data::Complex(properties) => {
                let resource = node.resource || node.ty.is_resource();
                let mut object = Map::with_capacity(properties.len() + usize::from(resource));
                if resource && let Some(name) = self.fhir_type(id) {
                    object.insert("resourceType".to_owned(), Value::String(name));
                }
                self.write_properties(properties, &mut object);
                Value::Object(object)
            }
        }
    }

    /// Puts `@type` first in the JSON of a value whose type the element does not give: any value
    /// of a polymorphic element, or a value of a type other than the element's own.
    fn name_type(&self, property: &Property, value: NodeId, json: &mut Value) {
        let node = &self.nodes[value.0];
        if node.resource {
            return;
        }
        let Value::Object(object) = json else {
            return;
        };
        let differs = match (&property.declared, &node.ty) {
            (
                Type::Node {
                    structure: declared,
                    path: expected,
                },
                Type::Node {
                    structure: actual,
                    path,
                },
            ) => declared.url != actual.url || expected != path,
            _ => false,
        };
        if !(property.typed || differs) {
            return;
        }
        let Some(name) = type_label(&node.ty).or_else(|| node.type_name.clone()) else {
            return;
        };
        let mut named = Map::with_capacity(object.len() + 1);
        named.insert(TYPE_KEY.to_owned(), Value::String(name));
        named.extend(std::mem::take(object));
        *object = named;
    }

    /// A primitive's `id` and `extension` as the `_name` object, if it has any.
    fn primitive_element(&self, id: NodeId) -> Option<Value> {
        match &self.nodes[id.0].data {
            Data::Primitive(_, properties) if !properties.is_empty() => {
                let mut object = Map::with_capacity(properties.len());
                self.write_properties(properties, &mut object);
                (!object.is_empty()).then_some(Value::Object(object))
            }
            _ => None,
        }
    }

    fn write_properties(&self, properties: &[Property], object: &mut Map<String, Value>) {
        let order = |p: &Property| p.index.unwrap_or(usize::MAX);
        if properties.is_sorted_by_key(order) {
            self.write_ordered(properties.iter(), object);
        } else {
            let mut ordered: Vec<_> = properties.iter().collect();
            ordered.sort_by_key(|p| order(p));
            self.write_ordered(ordered.into_iter(), object);
        }
    }

    fn write_ordered<'a>(
        &self,
        properties: impl Iterator<Item = &'a Property>,
        object: &mut Map<String, Value>,
    ) {
        for property in properties {
            let mut values = property
                .values
                .iter()
                .map(|&value| {
                    let mut json = self.to_json(value);
                    if !property.choice {
                        self.name_type(property, value, &mut json);
                    }
                    (value, json, self.primitive_element(value))
                })
                .filter(|(_, json, element)| !is_empty(json) || element.is_some());
            let mut put = |key: String, json: Value, element: Option<Value>| {
                let metadata = element.map(|e| (format!("_{key}"), e));
                if !json.is_null() {
                    object.insert(key, json);
                }
                if let Some((key, value)) = metadata {
                    object.insert(key, value);
                }
            };
            if property.choice {
                for (value, json, element) in values {
                    let suffix = self
                        .fhir_type(value)
                        .map(|t| capitalize(&t))
                        .unwrap_or_default();
                    put(format!("{}{suffix}", property.name), json, element);
                }
            } else if property.many {
                // Allocate each parallel array only when its first non-null
                // value is present. Preserve the indices of extension-only items.
                let mut jsons = Vec::new();
                let mut elements = Vec::new();
                for (index, (_, json, element)) in values.enumerate() {
                    if !json.is_null() || !jsons.is_empty() {
                        if jsons.is_empty() {
                            jsons.reserve_exact(property.values.len());
                            jsons.resize(index, Value::Null);
                        }
                        jsons.push(json);
                    }
                    if element.is_some() || !elements.is_empty() {
                        if elements.is_empty() {
                            elements.reserve_exact(property.values.len());
                            elements.resize(index, Value::Null);
                        }
                        elements.push(element.unwrap_or(Value::Null));
                    }
                }
                if !jsons.is_empty() {
                    object.insert(property.name.clone(), Value::Array(jsons));
                }
                if !elements.is_empty() {
                    object.insert(format!("_{}", property.name), Value::Array(elements));
                }
            } else if let Some((_, json, element)) = values.next_back() {
                put(property.name.clone(), json, element);
            }
        }
    }
}

/// Where an element goes when a node is written: elements a base structure defines come before
/// the structure's own (`Resource.meta` before `Patient.identifier`), each in definition order.
fn element_order(ty: &Type, found: &fml_check::ElementRef, types: &Types<'_>) -> Option<usize> {
    let index = found.element.index?;
    let Type::Node { structure, path } = ty else {
        return Some(index);
    };
    if !path.is_empty() {
        return Some(index);
    }
    // How far up the base chain the element's owner is.
    let mut depth = 0;
    let mut current = Some(structure.clone());
    while let Some(structure) = current {
        if structure.url == found.owner.url || depth >= 32 {
            break;
        }
        depth += 1;
        current = structure
            .base
            .as_deref()
            .and_then(|base| types.definitions.structure(base));
    }
    Some((64 - depth.min(63)) * 1_000_000 + index)
}

/// Borrow scalar and repeating fields through the same iterator.
fn items(value: &Value) -> &[Value] {
    match value {
        Value::Array(values) => values,
        single => std::slice::from_ref(single),
    }
}

/// Values left out of the output: unassigned primitives and elements with no content.
fn is_empty(json: &Value) -> bool {
    match json {
        Value::Null => true,
        Value::Object(map) => map.is_empty(),
        Value::Array(items) => items.is_empty(),
        _ => false,
    }
}

/// How `@type` names a type: a logical model's types by structure name (`IVL_TS`), others by
/// type name. Backbone elements have no name of their own.
fn type_label(ty: &Type) -> Option<String> {
    match ty {
        Type::Node { structure, path } if path.is_empty() => {
            Some(if structure.kind == fml_check::Kind::Logical {
                structure.name.clone()
            } else {
                structure.type_name.clone()
            })
        }
        _ => None,
    }
}

pub(crate) fn capitalize(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn primitive_metadata_is_loaded_without_intermediate_nodes() {
        let mut tree = Tree::default();
        let types = Types::new(&fml_check::NoDefinitions);
        let input = json!({
            "given": ["Anna", null, "Lee"],
            "_given": [{"id": "first"}, {"id":"missing"}, null],
            "_family": {"id": "only"}
        });
        let root = tree.load(&input, Type::Unknown, &types);
        // Root, four primitives and three id nodes. No orphan metadata holders.
        assert_eq!(tree.len(), 8);
        assert_eq!(tree.to_json(root), input);
    }

    #[test]
    fn single_shadow_matches_only_its_primitive_even_when_listed_first() {
        let mut tree = Tree::default();
        let types = Types::new(&fml_check::NoDefinitions);
        let input = json!({
            "_given": [null, {"id":"middle"}],
            "family": "Lee",
            "given": ["Anna", "M"]
        });
        let root = tree.load(&input, Type::Unknown, &types);
        assert_eq!(tree.to_json(root), input);
    }

    #[test]
    fn exact_children_borrow_the_original_order_and_choices_keep_their_type() {
        let mut tree = Tree::default();
        let types = Types::new(&fml_check::NoDefinitions);
        let root = tree.load(&json!({"given":["Jane", "Q"]}), Type::Unknown, &types);
        let ids = tree.children(root, "given");
        assert!(matches!(ids, Cow::Borrowed(_)));
        assert_eq!(ids.len(), 2);
        assert_eq!(tree.text(ids[0]).as_deref(), Some("Jane"));
        assert_eq!(tree.text(ids[1]).as_deref(), Some("Q"));
        assert_eq!(tree.children(ids[1], "value").as_ref(), &[ids[1]]);
        assert!(tree.children(root, "missing").is_empty());

        let choice = tree.create(Type::Unknown, None);
        let value = tree.primitive(json!("test"), Type::Unknown, Some("string".into()));
        tree.properties_mut(choice).push(Property {
            name: "value".into(),
            choice: true,
            typed: false,
            declared: Type::Unknown,
            many: false,
            index: None,
            values: Children::One(value),
        });
        assert_eq!(tree.children(choice, "value").as_ref(), &[value]);
        assert_eq!(tree.children(choice, "valueString").as_ref(), &[value]);
        assert!(tree.children(choice, "valueBoolean").is_empty());
    }

    #[test]
    fn assignment_copies_descendants_without_an_unused_root() {
        let mut tree = Tree::default();
        let types = Types::new(&fml_check::NoDefinitions);
        let original = json!({"family":"Doe","given":["Jane","J"]});
        let source = tree.load(&original, Type::Unknown, &types);
        let dest = tree.create(Type::Unknown, None);
        let before = tree.len();
        tree.assign(dest, source);
        assert_eq!(tree.len() - before, tree.reachable(source).len() - 1);
        assert_eq!(tree.to_json(dest), original);
        assert!(tree.reachable(dest).is_disjoint(&tree.reachable(source)));
        let replacement = tree.primitive(json!("New"), Type::Unknown, None);
        let family = tree.children(dest, "family")[0];
        let before = tree.len();
        tree.assign(family, replacement);
        assert_eq!(tree.len(), before);
        assert_eq!(tree.to_json(dest)["family"], "New");
        assert_eq!(tree.to_json(source), original);
        tree.assign(dest, dest);
        assert_eq!(tree.to_json(dest)["given"], original["given"]);
    }
}
