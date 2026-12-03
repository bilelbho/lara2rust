//! Reading `composer.json` and `composer.lock`.

use std::fs;
use std::path::Path;

use anyhow::{Context, Result};
use serde::Serialize;
use serde_json::Value;

/// A Composer dependency.
#[derive(Debug, Clone, Serialize)]
pub struct Dependency {
    pub name: String,
    /// The version constraint from `composer.json`.
    pub constraint: String,
    /// The locked version from `composer.lock`, when present.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub locked: Option<String>,
    /// Whether the package is in `require-dev`.
    pub dev: bool,
}

/// What lara2rust needs from a project's Composer files.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Composer {
    pub name: Option<String>,
    pub php: Option<String>,
    pub dependencies: Vec<Dependency>,
}

impl Composer {
    /// Reads `composer.json`, and `composer.lock` when it exists. A missing
    /// `composer.json` gives an empty result.
    pub fn load(root: &Path) -> Result<Self> {
        let Some(manifest) = read_json(&root.join("composer.json"))? else { return Ok(Self::default()) };
        let lock = read_json(&root.join("composer.lock"))?;

        let locked_version = |name: &str| -> Option<String> {
            let lock = lock.as_ref()?;
            ["packages", "packages-dev"].iter().find_map(|section| {
                lock.get(section)?.as_array()?.iter().find_map(|package| {
                    (package.get("name")?.as_str()? == name)
                        .then(|| {
                            package.get("version")?.as_str().map(|version| version.trim_start_matches('v').to_owned())
                        })
                        .flatten()
                })
            })
        };

        let mut dependencies = Vec::new();
        let mut php = None;
        for (section, dev) in [("require", false), ("require-dev", true)] {
            let Some(require) = manifest.get(section).and_then(Value::as_object) else { continue };
            for (name, constraint) in require {
                let constraint = constraint.as_str().unwrap_or_default().to_owned();
                if name == "php" {
                    php = Some(constraint);
                    continue;
                }
                if name.starts_with("ext-") {
                    continue;
                }
                dependencies.push(Dependency { name: name.clone(), locked: locked_version(name), constraint, dev });
            }
        }

        Ok(Self { name: manifest.get("name").and_then(Value::as_str).map(str::to_owned), php, dependencies })
    }

    /// The Laravel framework version, locked if known, otherwise the constraint.
    pub fn laravel_version(&self) -> Option<String> {
        self.dependency("laravel/framework")
            .map(|dependency| dependency.locked.clone().unwrap_or_else(|| dependency.constraint.clone()))
    }

    pub fn dependency(&self, name: &str) -> Option<&Dependency> {
        self.dependencies.iter().find(|dependency| dependency.name == name)
    }

    pub fn has(&self, name: &str) -> bool {
        self.dependency(name).is_some()
    }
}

fn read_json(path: &Path) -> Result<Option<Value>> {
    match fs::read_to_string(path) {
        Ok(text) => {
            serde_json::from_str(&text).map(Some).with_context(|| format!("{} is not valid JSON", path.display()))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("cannot read {}", path.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_requirements_and_locked_versions() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("composer.json"),
            r#"{"name":"acme/blog","require":{"php":"^8.2","ext-json":"*","laravel/framework":"^11.0"},"require-dev":{"pestphp/pest":"^3.0"}}"#,
        )
        .unwrap();
        fs::write(
            dir.path().join("composer.lock"),
            r#"{"packages":[{"name":"laravel/framework","version":"v11.9.2"}],"packages-dev":[]}"#,
        )
        .unwrap();

        let composer = Composer::load(dir.path()).unwrap();
        assert_eq!(composer.name.as_deref(), Some("acme/blog"));
        assert_eq!(composer.php.as_deref(), Some("^8.2"));
        assert_eq!(composer.laravel_version().as_deref(), Some("11.9.2"));
        assert!(composer.dependency("pestphp/pest").unwrap().dev);
        assert!(!composer.has("ext-json"));
    }
}
