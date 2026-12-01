//! Classes from the Synixe mods in the modpack, so missions can be checked for classes that
//! were renamed or removed.
//!
//! The classes come from the Swifty repository players download. Only each PBO's `config.bin`
//! is fetched, with a range request, using the offsets in the mod's `mod.srf`.

use std::{
    collections::{HashMap, HashSet},
    io::Cursor,
    ops::Range,
    path::Path,
    sync::OnceLock,
};

use hemtt_config::{rapify::Derapify, Config, Property, Value};
use hemtt_workspace::reporting::Processed;

use crate::annotation::{Annotation, Level};

/// The Synixe modpack's Swifty repository
pub const DEFAULT_MODPACK: &str = "https://cdn.synixe.contractors/repo/main";
/// Set to a Swifty repository URL to check against it, or `off` to skip the check
pub const MODPACK_ENV: &str = "MISSIONREVIEWER_MODPACK";

/// Only classes with this prefix are checked, they are the ones from the Synixe mods
const PREFIX: &str = "synixe_";
/// The config roots whose classes missions can reference
const ROOTS: [&str; 5] = [
    "CfgVehicles",
    "CfgWeapons",
    "CfgMagazines",
    "CfgGlasses",
    "CfgPatches",
];
/// Keys inside `Inventory` that hold a value which isn't a class
const INVENTORY_SKIP: [&str; 1] = ["firemode"];

static CLASSES: OnceLock<Option<HashSet<String>>> = OnceLock::new();

/// Load the classes from a Swifty repository. Without a URL, or when loading fails, the check
/// is skipped. Only the first call has an effect.
pub fn init(url: Option<&str>) {
    CLASSES.get_or_init(|| {
        let url = url.filter(|u| !u.is_empty() && *u != "off")?;
        match load(url.trim_end_matches('/')) {
            Ok(classes) => {
                eprintln!("Loaded {} Synixe classes from the modpack", classes.len());
                Some(classes)
            }
            Err(e) => {
                eprintln!("Skipping the modpack class check: {e}");
                None
            }
        }
    });
}

/// Unknown Synixe classes in a mission, once per class
pub fn check(dir: &Path, mission: (&Processed, &Config)) -> Vec<Annotation> {
    let Some(Some(classes)) = CLASSES.get() else {
        return Vec::new();
    };
    unknown_classes(mission.1, classes)
        .into_iter()
        .map(|(class, span)| {
            Annotation::new(
                Some(mission.0),
                dir.join("mission.sqm").display().to_string(),
                span,
                format!(
                    "`{class}` isn't in the Synixe mods in the modpack. It was probably renamed or removed, or isn't released yet"
                ),
                Level::Error,
            )
        })
        .collect()
}

/// Synixe classes the mission uses that aren't in `classes`, with where each is first used
pub fn unknown_classes(mission: &Config, classes: &HashSet<String>) -> Vec<(String, Range<usize>)> {
    let mut found: HashMap<String, (String, Range<usize>)> = HashMap::new();
    walk(&mission.0, Context::Other, &mut |value, span| {
        let lower = value.to_lowercase();
        if lower.starts_with(PREFIX) && !classes.contains(&lower) {
            found
                .entry(lower)
                .or_insert_with(|| (value.to_string(), span.clone()));
        }
    });
    let mut found = found.into_values().collect::<Vec<_>>();
    found.sort_by_key(|(_, span)| span.start);
    found
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Context {
    Other,
    Inventory,
    AddonsMetaData,
}

fn walk(properties: &[Property], context: Context, found: &mut impl FnMut(&str, &Range<usize>)) {
    for property in properties {
        match property {
            Property::Class(class) => {
                let name = class
                    .name()
                    .map(|n| n.as_str().to_string())
                    .unwrap_or_default();
                let context = match name.as_str() {
                    _ if context != Context::Other => context,
                    n if n.eq_ignore_ascii_case("Inventory") => Context::Inventory,
                    n if n.eq_ignore_ascii_case("AddonsMetaData") => Context::AddonsMetaData,
                    _ => Context::Other,
                };
                walk(class.properties(), context, found);
            }
            Property::Entry {
                name,
                value: Value::Str(value),
                ..
            } => {
                let key = name.as_str();
                let checked = match context {
                    Context::Other => key.eq_ignore_ascii_case("type"),
                    Context::Inventory => {
                        !INVENTORY_SKIP.iter().any(|s| key.eq_ignore_ascii_case(s))
                    }
                    Context::AddonsMetaData => key.eq_ignore_ascii_case("className"),
                };
                let text = value.value();
                // Only plain class names, not lists or `weapon:mode` pairs
                if checked && !text.contains([',', ':', ' ']) {
                    found(text, value.span());
                }
            }
            _ => {}
        }
    }
}

fn load(url: &str) -> Result<HashSet<String>, String> {
    let repo: serde_json::Value = get_json(&format!("{url}/repo.json"))?;
    let mods = ["requiredMods", "optionalMods"]
        .iter()
        .filter_map(|key| repo.get(key).and_then(serde_json::Value::as_array))
        .flatten()
        .filter_map(|m| m.get("modName").and_then(serde_json::Value::as_str))
        .filter(|name| name.to_lowercase().starts_with("@synixe_"))
        .map(str::to_string)
        .collect::<Vec<_>>();
    if mods.is_empty() {
        return Err("the repository has no Synixe mods".to_string());
    }
    let mut classes = HashSet::new();
    for name in mods {
        let srf: serde_json::Value = get_json(&format!("{url}/{name}/mod.srf"))?;
        let files = srf
            .get("Files")
            .and_then(serde_json::Value::as_array)
            .ok_or_else(|| format!("{name}/mod.srf has no files"))?;
        for file in files {
            let Some(path) = file.get("Path").and_then(serde_json::Value::as_str) else {
                continue;
            };
            if !path.to_lowercase().ends_with(".pbo") {
                continue;
            }
            // A PBO can hold sub-addons, each with its own config (`militia\config.bin`)
            let configs = file
                .get("Parts")
                .and_then(serde_json::Value::as_array)
                .into_iter()
                .flatten()
                .filter(|p| {
                    p.get("Path")
                        .and_then(serde_json::Value::as_str)
                        .is_some_and(|p| {
                            let p = p.to_lowercase().replace('/', "\\");
                            p == "config.bin" || p.ends_with("\\config.bin")
                        })
                });
            for config in configs {
                let start = config.get("Start").and_then(serde_json::Value::as_u64);
                let length = config.get("Length").and_then(serde_json::Value::as_u64);
                let (Some(start), Some(length)) = (start, length) else {
                    continue;
                };
                let bytes = get_range(&format!("{url}/{name}/{path}"), start, length)?;
                let config = Config::derapify(&mut Cursor::new(bytes))
                    .map_err(|e| format!("{name}/{path}: config.bin can't be read: {e}"))?;
                collect(&config, &mut classes);
            }
        }
    }
    Ok(classes)
}

/// The class names under the config roots, lowercase
pub fn collect(config: &Config, classes: &mut HashSet<String>) {
    for property in &config.0 {
        let Property::Class(root) = property else {
            continue;
        };
        let Some(root_name) = root.name() else {
            continue;
        };
        if !ROOTS
            .iter()
            .any(|r| root_name.as_str().eq_ignore_ascii_case(r))
        {
            continue;
        }
        for child in root.properties() {
            if let Property::Class(class @ hemtt_config::Class::Local { .. }) = child {
                if let Some(name) = class.name() {
                    classes.insert(name.as_str().to_lowercase());
                }
            }
        }
    }
}

fn get_json(url: &str) -> Result<serde_json::Value, String> {
    let text = ureq::get(url)
        .call()
        .map_err(|e| format!("{url}: {e}"))?
        .body_mut()
        .read_to_string()
        .map_err(|e| format!("{url}: {e}"))?;
    // Swifty writes its JSON with a byte order mark
    serde_json::from_str(text.trim_start_matches('\u{feff}')).map_err(|e| format!("{url}: {e}"))
}

fn get_range(url: &str, start: u64, length: u64) -> Result<Vec<u8>, String> {
    if length == 0 {
        return Err(format!("{url}: empty config.bin"));
    }
    let bytes = ureq::get(url)
        .header("Range", &format!("bytes={start}-{}", start + length - 1))
        .call()
        .map_err(|e| format!("{url}: {e}"))?
        .body_mut()
        .with_config()
        .limit(256 * 1024 * 1024)
        .read_to_vec()
        .map_err(|e| format!("{url}: {e}"))?;
    if bytes.len() as u64 != length {
        return Err(format!(
            "{url}: expected {length} bytes of config.bin, got {}",
            bytes.len()
        ));
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use std::{collections::HashSet, path::Path};

    use super::unknown_classes;
    use crate::mission::read_mission;

    #[test]
    fn reports_missing_synixe_classes_once() {
        let (_, mission) =
            read_mission(Path::new("tests/CO30_Brett_GrandioseTeachings.Tanoa")).expect("fixture");
        // Nothing is known, so every Synixe class is reported, each once
        let unknown = unknown_classes(mission.config(), &HashSet::new());
        assert!(!unknown.is_empty());
        let mut seen = HashSet::new();
        for (class, _) in &unknown {
            assert!(class.to_lowercase().starts_with("synixe_"));
            assert!(seen.insert(class.to_lowercase()), "{class} reported twice");
            assert!(!class.contains([':', ',', ' ']));
        }
        // Once all of them are known, nothing is reported
        let known = unknown
            .iter()
            .map(|(c, _)| c.to_lowercase())
            .collect::<HashSet<_>>();
        assert!(unknown_classes(mission.config(), &known).is_empty());
    }
}
