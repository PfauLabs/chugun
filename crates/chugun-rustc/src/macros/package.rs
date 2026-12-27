use std::path::Path;

/// A package of a registry, by the name of its source directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Package {
    pub name: String,
    pub version: String,
}

impl Package {
    /// The package whose sources start at `root`.
    #[must_use]
    pub fn of_root(root: &Path, cargo_home: Option<&Path>) -> Option<Self> {
        let base = cargo_home?.join("registry").join("src");
        let mut parts = root.strip_prefix(base).ok()?.components();
        parts.next()?;
        Self::of_dir(parts.next()?.as_os_str().to_str()?)
    }

    /// Splits `name-1.2.3` at the first dash that is followed by a semantic version.
    fn of_dir(dir: &str) -> Option<Self> {
        dir.match_indices('-').find_map(|(at, dash)| {
            let (name, rest) = dir.split_at_checked(at)?;
            let version = rest.strip_prefix(dash)?;
            let core = version.split(['-', '+']).next()?;
            let numeric = core.split('.').count() == 3
                && core
                    .split('.')
                    .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
            numeric.then(|| Self {
                name: name.to_owned(),
                version: version.to_owned(),
            })
        })
    }

    /// The name and the version, as the lists write them.
    #[must_use]
    pub fn id(&self) -> String {
        format!("{}-{}", self.name, self.version)
    }
}
