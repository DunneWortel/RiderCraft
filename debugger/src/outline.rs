//! What an assembly declares for others, as XAML wants to know it.

use anyhow::Result;

use crate::metadata::{Image, Metadata, Reader, Sig, row_of, table::*, table_of, token};

/// A public type. Names are full, without the marks for type parameters.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Type {
    pub space: String,
    pub name: String,
    pub base: String,
    /// Whether a program can create one without arguments.
    pub made: bool,
    /// Those that can be set or hold a list, and their types.
    pub properties: Vec<(String, String)>,
    pub events: Vec<String>,
    /// What it lends to others, as `Grid.Row`, and their types.
    pub attached: Vec<(String, String)>,
    /// The names of an enum's values, or of the values it has for itself, as `Brushes.Red`.
    pub values: Vec<String>,
    pub is_enum: bool,
}

impl Type {
    pub fn full(&self) -> String {
        if self.space.is_empty() { self.name.clone() } else { format!("{}.{}", self.space, self.name) }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Outline {
    pub assembly: String,
    pub types: Vec<Type>,
    /// The XML namespaces it sets up: the address, and a namespace of its types.
    pub spaces: Vec<(String, String)>,
}

/// Reads an assembly file.
pub fn outline(data: &[u8]) -> Result<Outline> {
    let meta = Image::parse(data, false)?.metadata()?;
    let mut spaces = Vec::new();
    for (name, value) in meta.attributes(token(ASSEMBLY, 1)) {
        if name.ends_with(".XmlnsDefinitionAttribute") {
            let mut reader = Reader(value);
            reader.u16();
            if let (Some(address), Some(space)) = (reader.text(), reader.text()) {
                spaces.push((address, space));
            }
        }
    }
    // Which rows of each table belong to a type, looked up once.
    let maps = |map: u8| -> std::collections::HashMap<u32, u32> {
        (1..=meta.rows(map)).map(|row| (meta.cell(map, row, 0), row)).collect()
    };
    let (events, properties) = (maps(EVENT_MAP), maps(PROPERTY_MAP));
    let mut types = Vec::new();
    for row in 1..=meta.rows(TYPE_DEF) {
        let of = token(TYPE_DEF, row);
        // Public, on its own, and no interface.
        let flags = meta.type_flags(of);
        if flags & 7 != 1 || flags & 0x20 != 0 {
            continue;
        }
        let full = meta.string(TYPE_DEF, row, 1);
        let name = full.split('`').next().unwrap_or_default().to_string();
        let base = referred(&meta, meta.coded(TYPE_DEF, row, 3));
        let mut one = Type {
            space: meta.string(TYPE_DEF, row, 2).to_string(),
            is_enum: base == "System.Enum",
            name,
            base,
            ..Type::default()
        };
        if one.is_enum {
            let names = meta.fields(of).filter(|field| meta.field_flags(*field) & 0x57 == 0x56);
            one.values = names.map(|field| meta.field_name(field).to_string()).collect();
            types.push(one);
            continue;
        }
        for method in meta.methods(of) {
            // Public ones.
            let flags = meta.method_flags(method);
            if flags & 7 != 6 {
                continue;
            }
            let name = meta.method_name(method);
            if name == ".ctor" {
                one.made |= meta.method_signature(method).params.is_empty();
            } else if flags & 0x10 != 0
                && let Some(name) = name.strip_prefix("Set").filter(|name| !name.is_empty())
            {
                let signature = meta.method_signature(method);
                if let [_, value] = &signature.params[..] {
                    one.attached.push((name.to_string(), named(&meta, value)));
                }
            }
        }
        one.made &= meta.type_flags(of) & 0x80 == 0 && !full.contains('`');
        for row in properties.get(&row).into_iter().flat_map(|row| meta.span(PROPERTY_MAP, *row, 1, PROPERTY)) {
            let property = token(PROPERTY, row);
            let Some(get) = meta.accessor(property, 2) else { continue };
            let name = meta.property_name(property);
            let signature = meta.method_signature(get);
            if meta.method_flags(get) & 7 != 6 || name.contains('.') || !signature.params.is_empty() {
                continue;
            }
            let kind = named(&meta, &signature.returns);
            if meta.is_static(get) {
                one.values.push(name.to_string());
                continue;
            }
            let set = meta.accessor(property, 1).is_some_and(|set| meta.method_flags(set) & 7 == 6);
            let list = ["Collection", "List", "Classes", "Dictionary", "Definitions"].iter().any(|end| kind.ends_with(end));
            if set || list {
                one.properties.push((name.to_string(), kind));
            }
        }
        for row in events.get(&row).into_iter().flat_map(|row| meta.span(EVENT_MAP, *row, 1, EVENT)) {
            one.events.push(meta.string(EVENT, row, 1).to_string());
        }
        types.push(one);
    }
    Ok(Outline { assembly: meta.string(ASSEMBLY, 1, 7).to_string(), types, spaces })
}

/// A type's full name. What it is made of is left out, but for a value that may be missing.
fn named(meta: &Metadata, kind: &Sig) -> String {
    match kind {
        Sig::Named { token, args, .. } => match (referred(meta, *token), &args[..]) {
            (name, [inner]) if name == "System.Nullable" => named(meta, inner),
            (name, _) => name,
        },
        Sig::Prim(0x02) => "System.Boolean".into(),
        Sig::Prim(0x0E) => "System.String".into(),
        Sig::Prim(0x1C) => "System.Object".into(),
        Sig::Prim(_) => "System.Double".into(),
        _ => String::new(),
    }
}

fn referred(meta: &Metadata, of: u32) -> String {
    if table_of(of) == TYPE_SPEC {
        return named(meta, &Sig::read(&mut Reader(meta.blob(TYPE_SPEC, row_of(of), 0))));
    }
    meta.type_name(of).split('`').next().unwrap_or_default().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Needs the .NET desktop packs: `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn reads_wpf() {
        let packs = std::path::Path::new(r"C:\Program Files\dotnet\packs\Microsoft.WindowsDesktop.App.Ref");
        let version = std::fs::read_dir(packs).unwrap().flatten().last().unwrap().path().join("ref");
        let folder = std::fs::read_dir(version).unwrap().flatten().last().unwrap().path();
        let found = outline(&std::fs::read(folder.join("PresentationFramework.dll")).unwrap()).unwrap();
        assert_eq!(found.assembly, "PresentationFramework");
        let spaces = "http://schemas.microsoft.com/winfx/2006/xaml/presentation";
        assert!(found.spaces.contains(&(spaces.into(), "System.Windows.Controls".into())));
        let one = |name: &str| found.types.iter().find(|one| one.full() == name).unwrap();
        let button = one("System.Windows.Controls.Button");
        assert_eq!(button.base, "System.Windows.Controls.Primitives.ButtonBase");
        assert!(button.made && !one("System.Windows.Controls.Primitives.ButtonBase").made);
        assert!(button.properties.contains(&("IsDefault".into(), "System.Boolean".into())));
        let grid = one("System.Windows.Controls.Grid");
        assert!(grid.attached.iter().any(|(name, _)| name == "Row"));
        assert!(grid.properties.iter().any(|(name, _)| name == "RowDefinitions"));
        assert!(one("System.Windows.Controls.Primitives.ButtonBase").events.contains(&"Click".into()));
        assert!(one("System.Windows.Controls.SelectionMode").values.contains(&"Multiple".into()));
    }
}
