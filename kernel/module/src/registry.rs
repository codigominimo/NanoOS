//! Module registry: what is installed, what is running and why.
//!
//! A module is *installed* when it is a root (asked for by the base system,
//! hardware detection, the boot profile or the user) or a dependency of one.
//! The installed set is always recomputed from the roots, so a component
//! shared by two roots is installed once and survives until the last one is
//! removed, with no reference counters to drift.  *Active* modules are the
//! installed ones whose runtime has been started.
//!
//! Manifests are parsed again each time they are needed, so the registry
//! itself costs one byte of origin and two bits per catalog entry.

use core::fmt;

use crate::manifest::{Activation, Kind, Manifest, Match, Requirement, Version};
use crate::pci::Device;

/// Largest catalog a registry accepts.
pub const MAX_MODULES: usize = 256;

/// A set of catalog indices.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub struct Set([u64; MAX_MODULES / 64]);

impl Set {
    pub fn contains(&self, index: usize) -> bool {
        self.0[index / 64] & (1 << (index % 64)) != 0
    }

    fn insert(&mut self, index: usize) {
        self.0[index / 64] |= 1 << (index % 64);
    }

    fn remove(&mut self, index: usize) {
        self.0[index / 64] &= !(1 << (index % 64));
    }

    pub fn len(&self) -> usize {
        self.0.iter().map(|word| word.count_ones() as usize).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Why a module is a root.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Origin {
    /// Not a root: installed only if something requires it.
    Dependency,
    Base,
    Hardware,
    Core,
    Profile,
    User,
}

impl Origin {
    pub fn name(self) -> &'static str {
        match self {
            Origin::Dependency => "dependency",
            Origin::Base => "base",
            Origin::Hardware => "hardware",
            Origin::Core => "core",
            Origin::Profile => "profile",
            Origin::User => "user",
        }
    }
}

/// What the machine offers.
#[derive(Clone, Copy)]
pub struct Environment<'a> {
    pub arch: &'a str,
    pub devices: &'a [Device],
    /// Fixed platform devices, such as `i8042`.
    pub platform: &'a [&'a str],
}

/// Starts and stops the code behind a module.  Macro modules have none.
pub trait Runtime {
    fn start(&mut self, name: &str) -> Result<(), &'static str>;
    fn stop(&mut self, name: &str) -> Result<(), &'static str>;
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error<'a> {
    TooManyModules,
    BadManifest(usize),
    Duplicate(&'a str),
    Unknown,
    Architecture(&'a str),
    NoHardware(&'a str),
    NoProvider {
        module: &'a str,
        requirement: Requirement<'a>,
    },
    TooOld {
        module: &'a str,
        dependency: &'a str,
        found: Version,
    },
    Conflict(&'a str, &'a str),
    Cycle(&'a str),
    NotInstalled(&'a str),
    RequiredBy(&'a str, &'a str),
    Pinned(&'a str, Origin),
    InUse(&'a str, &'a str),
    NotUnloadable(&'a str),
    Failed(&'a str, &'static str),
}

impl fmt::Display for Error<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Error::TooManyModules => write!(f, "catalog exceeds {} modules", MAX_MODULES),
            Error::BadManifest(index) => write!(f, "manifest {} is invalid", index),
            Error::Duplicate(name) => write!(f, "module '{}' appears twice", name),
            Error::Unknown => write!(f, "no such module"),
            Error::Architecture(name) => {
                write!(f, "'{}' does not support this architecture", name)
            }
            Error::NoHardware(name) => write!(f, "no hardware for '{}'", name),
            Error::NoProvider {
                module,
                requirement: Requirement::Capability(capability),
            } => write!(f, "'{}' needs {}, which nothing provides", module, capability),
            Error::NoProvider {
                module,
                requirement: Requirement::Module { name, .. },
            } => write!(f, "'{}' needs unknown module '{}'", module, name),
            Error::TooOld {
                module,
                dependency,
                found,
            } => write!(
                f,
                "'{}' cannot use '{}' {}.{}.{}",
                module, dependency, found.major, found.minor, found.patch
            ),
            Error::Conflict(a, b) => write!(f, "'{}' conflicts with '{}'", a, b),
            Error::Cycle(name) => write!(f, "dependency cycle at '{}'", name),
            Error::NotInstalled(name) => write!(f, "'{}' is not installed", name),
            Error::RequiredBy(name, by) => write!(f, "'{}' is required by '{}'", name, by),
            Error::Pinned(name, origin) => {
                write!(f, "'{}' is pinned by {} selection", name, origin.name())
            }
            Error::InUse(name, by) => write!(f, "'{}' is in use by '{}'", name, by),
            Error::NotUnloadable(name) => {
                write!(f, "'{}' cannot be unloaded safely; it stays until reboot", name)
            }
            Error::Failed(name, reason) => write!(f, "'{}' failed: {}", name, reason),
        }
    }
}

pub struct Registry<'a> {
    catalog: &'a [&'a str],
    environment: Environment<'a>,
    origins: [Origin; MAX_MODULES],
    installed: Set,
    active: Set,
}

impl<'a> Registry<'a> {
    /// Validate every manifest in `catalog`.  Nothing is installed yet.
    pub fn new(
        catalog: &'a [&'a str],
        environment: Environment<'a>,
    ) -> Result<Self, Error<'a>> {
        if catalog.len() > MAX_MODULES {
            return Err(Error::TooManyModules);
        }
        for (index, text) in catalog.iter().enumerate() {
            let manifest = Manifest::parse(text).map_err(|_| Error::BadManifest(index))?;
            for other in &catalog[..index] {
                if Manifest::parse(other).is_ok_and(|other| other.name == manifest.name) {
                    return Err(Error::Duplicate(manifest.name));
                }
            }
        }
        Ok(Self {
            catalog,
            environment,
            origins: [Origin::Dependency; MAX_MODULES],
            installed: Set::default(),
            active: Set::default(),
        })
    }

    /// Grow the catalog, as local packages do once their disk can be read.
    /// `catalog` must start with the current one; state is kept.
    pub fn extend(&mut self, catalog: &'a [&'a str]) -> Result<(), Error<'a>> {
        if catalog.len() > MAX_MODULES || !catalog.starts_with(self.catalog) {
            return Err(Error::TooManyModules);
        }
        for (index, text) in catalog.iter().enumerate().skip(self.catalog.len()) {
            let manifest = Manifest::parse(text).map_err(|_| Error::BadManifest(index))?;
            for other in &catalog[..index] {
                if Manifest::parse(other).is_ok_and(|other| other.name == manifest.name) {
                    return Err(Error::Duplicate(manifest.name));
                }
            }
        }
        self.catalog = catalog;
        Ok(())
    }

    pub fn len(&self) -> usize {
        self.catalog.len()
    }

    pub fn is_empty(&self) -> bool {
        self.catalog.is_empty()
    }

    pub fn environment(&self) -> Environment<'a> {
        self.environment
    }

    pub fn manifest(&self, index: usize) -> Manifest<'a> {
        // `new` parsed every entry successfully.
        match Manifest::parse(self.catalog[index]) {
            Ok(manifest) => manifest,
            Err(_) => unreachable!(),
        }
    }

    pub fn find(&self, name: &str) -> Option<usize> {
        (0..self.len()).find(|&index| self.manifest(index).name == name)
    }

    pub fn origin(&self, index: usize) -> Origin {
        self.origins[index]
    }

    pub fn is_installed(&self, index: usize) -> bool {
        self.installed.contains(index)
    }

    pub fn is_active(&self, index: usize) -> bool {
        self.active.contains(index)
    }

    pub fn installed_count(&self) -> usize {
        self.installed.len()
    }

    pub fn active_count(&self) -> usize {
        self.active.len()
    }

    fn rule_hits(&self, rule: Match<'_>) -> bool {
        match rule {
            Match::Platform(name) => self.environment.platform.contains(&name),
            _ => self
                .environment
                .devices
                .iter()
                .any(|device| device.matches(rule)),
        }
    }

    /// A module without `match` rules needs no particular hardware.
    fn hardware_present(&self, manifest: &Manifest<'a>) -> bool {
        let mut rules = manifest.matches.iter().peekable();
        rules.peek().is_none() || rules.any(|rule| self.rule_hits(rule))
    }

    fn check_eligible(&self, manifest: &Manifest<'a>) -> Result<(), Error<'a>> {
        if !manifest.supports(self.environment.arch) {
            Err(Error::Architecture(manifest.name))
        } else if !self.hardware_present(manifest) {
            Err(Error::NoHardware(manifest.name))
        } else {
            Ok(())
        }
    }

    /// Name of the first installed module claiming `device`.
    pub fn driver_for(&self, device: &Device) -> Option<&'a str> {
        (0..self.len())
            .filter(|&index| self.is_installed(index))
            .map(|index| self.manifest(index))
            .find(|manifest| manifest.matches.iter().any(|rule| device.matches(rule)))
            .map(|manifest| manifest.name)
    }

    fn satisfies(&self, index: usize, requirement: Requirement<'a>) -> bool {
        let manifest = self.manifest(index);
        match requirement {
            Requirement::Module { name, minimum } => {
                manifest.name == name
                    && minimum.map_or(true, |minimum| manifest.version.satisfies(minimum))
            }
            Requirement::Capability(capability) => {
                manifest.provides.iter().any(|entry| entry == capability)
            }
        }
    }

    fn provider(&self, set: &Set, requirement: Requirement<'a>) -> Option<usize> {
        (0..self.len()).find(|&index| set.contains(index) && self.satisfies(index, requirement))
    }

    /// The dependency closure of `roots`, checked for conflicts.
    fn resolve(&self, roots: &Set) -> Result<Set, Error<'a>> {
        let mut set = *roots;
        for index in (0..self.len()).filter(|&index| roots.contains(index)) {
            self.check_eligible(&self.manifest(index))?;
        }
        loop {
            let before = set;
            for index in (0..self.len()).filter(|&index| before.contains(index)) {
                let manifest = self.manifest(index);
                for requirement in manifest.requires.iter() {
                    if self.provider(&set, requirement).is_some() {
                        continue;
                    }
                    let missing = Error::NoProvider {
                        module: manifest.name,
                        requirement,
                    };
                    let chosen = match requirement {
                        Requirement::Module { name, .. } => {
                            let found = self.find(name).ok_or(missing)?;
                            let dependency = self.manifest(found);
                            if !self.satisfies(found, requirement) {
                                return Err(Error::TooOld {
                                    module: manifest.name,
                                    dependency: dependency.name,
                                    found: dependency.version,
                                });
                            }
                            self.check_eligible(&dependency)?;
                            found
                        }
                        Requirement::Capability(_) => (0..self.len())
                            .find(|&candidate| {
                                self.satisfies(candidate, requirement)
                                    && self.check_eligible(&self.manifest(candidate)).is_ok()
                            })
                            .ok_or(missing)?,
                    };
                    set.insert(chosen);
                }
            }
            if set == before {
                break;
            }
        }
        for index in (0..self.len()).filter(|&index| set.contains(index)) {
            let manifest = self.manifest(index);
            for conflict in manifest.conflicts.iter() {
                if let Some(other) = self.find(conflict).filter(|&other| set.contains(other)) {
                    return Err(Error::Conflict(manifest.name, self.manifest(other).name));
                }
            }
        }
        Ok(set)
    }

    fn roots(&self) -> Set {
        let mut roots = Set::default();
        for index in 0..self.len() {
            if self.origins[index] != Origin::Dependency {
                roots.insert(index);
            }
        }
        roots
    }

    /// Select what this machine needs: every eligible base module, every
    /// driver with matching hardware and every core module whose requirements
    /// can be met.  Nothing is started.
    pub fn detect(&mut self) -> Result<(), Error<'a>> {
        for wanted in [Kind::Base, Kind::Driver, Kind::Core] {
            for index in 0..self.len() {
                let manifest = self.manifest(index);
                if manifest.kind != wanted || self.check_eligible(&manifest).is_err() {
                    continue;
                }
                if wanted == Kind::Driver && manifest.matches.iter().next().is_none() {
                    continue;
                }
                let origin = match wanted {
                    Kind::Base => Origin::Base,
                    Kind::Driver => Origin::Hardware,
                    _ => Origin::Core,
                };
                let mut roots = self.roots();
                roots.insert(index);
                match self.resolve(&roots) {
                    Ok(set) => {
                        self.origins[index] = origin;
                        self.installed = set;
                    }
                    // An optional core capability without its hardware is
                    // simply not installed; a broken base or driver is a bug.
                    Err(_) if wanted == Kind::Core => {}
                    Err(error) => return Err(error),
                }
            }
        }
        Ok(())
    }

    /// Install `name` and its dependencies, then start the new modules whose
    /// activation is `boot`.  On failure the registry is left as it was.
    /// Returns how many modules became installed.
    pub fn install(
        &mut self,
        name: &str,
        origin: Origin,
        runtime: Option<&mut dyn Runtime>,
    ) -> Result<usize, Error<'a>> {
        let index = self.find(name).ok_or(Error::Unknown)?;
        let mut roots = self.roots();
        roots.insert(index);
        let next = self.resolve(&roots)?;

        let previous = (self.installed, self.active, self.origins[index]);
        let added = next.len() - previous.0.len();
        self.installed = next;
        if self.origins[index] == Origin::Dependency {
            self.origins[index] = origin;
        }
        if let Some(runtime) = runtime {
            for new in 0..self.len() {
                if !next.contains(new)
                    || previous.0.contains(new)
                    || self.manifest(new).activation != Activation::Boot
                {
                    continue;
                }
                if let Err(error) = self.start(new, runtime) {
                    self.stop_all(&previous.1, runtime);
                    self.installed = previous.0;
                    self.origins[index] = previous.2;
                    return Err(error);
                }
            }
        }
        Ok(added)
    }

    /// Remove the root `name` and every dependency nothing else needs.
    /// Returns how many modules stopped being installed.
    pub fn remove(
        &mut self,
        name: &str,
        runtime: &mut dyn Runtime,
    ) -> Result<usize, Error<'a>> {
        let index = self.find(name).ok_or(Error::Unknown)?;
        let manifest = self.manifest(index);
        if !self.installed.contains(index) {
            return Err(Error::NotInstalled(manifest.name));
        }
        match self.origins[index] {
            origin @ (Origin::Base | Origin::Hardware) => {
                return Err(Error::Pinned(manifest.name, origin))
            }
            Origin::Dependency => {
                return Err(Error::RequiredBy(manifest.name, self.dependent_of(index)))
            }
            _ => {}
        }
        let mut roots = self.roots();
        roots.remove(index);
        let next = self.resolve(&roots)?;
        if next.contains(index) {
            // Still needed by another root: it stays, but is no longer a root.
            self.origins[index] = Origin::Dependency;
            return Err(Error::RequiredBy(manifest.name, self.dependent_of(index)));
        }
        for leaving in 0..self.len() {
            if self.active.contains(leaving) && !next.contains(leaving) {
                let manifest = self.manifest(leaving);
                if !manifest.unloadable {
                    return Err(Error::NotUnloadable(manifest.name));
                }
            }
        }

        let mut keep = self.active;
        for leaving in 0..self.len() {
            if !next.contains(leaving) {
                keep.remove(leaving);
            }
        }
        self.stop_all(&keep, runtime);
        if let Some(stuck) = (0..self.len())
            .find(|&module| self.active.contains(module) && !next.contains(module))
        {
            return Err(Error::Failed(self.manifest(stuck).name, "could not stop"));
        }
        let removed = self.installed.len() - next.len();
        self.installed = next;
        self.origins[index] = Origin::Dependency;
        Ok(removed)
    }

    fn dependent_of(&self, index: usize) -> &'a str {
        (0..self.len())
            .filter(|&other| other != index && self.installed.contains(other))
            .map(|other| self.manifest(other))
            .find(|manifest| {
                manifest
                    .requires
                    .iter()
                    .any(|requirement| self.satisfies(index, requirement))
            })
            .map_or("another module", |manifest| manifest.name)
    }

    /// Start `index`, starting whatever it requires first.  If any step fails,
    /// the modules started by this call are stopped again.
    pub fn start(
        &mut self,
        index: usize,
        runtime: &mut dyn Runtime,
    ) -> Result<(), Error<'a>> {
        if !self.installed.contains(index) {
            return Err(Error::NotInstalled(self.manifest(index).name));
        }
        // Everything that has to be running for `index` to run.
        let mut needed = Set::default();
        needed.insert(index);
        loop {
            let before = needed;
            for module in (0..self.len()).filter(|&module| before.contains(module)) {
                for requirement in self.manifest(module).requires.iter() {
                    if self.provider(&needed, requirement).is_none() {
                        if let Some(found) = self
                            .provider(&self.active, requirement)
                            .or_else(|| self.provider(&self.installed, requirement))
                        {
                            needed.insert(found);
                        }
                    }
                }
            }
            if needed == before {
                break;
            }
        }

        let was_active = self.active;
        loop {
            let mut progressed = false;
            let mut waiting = None;
            for module in 0..self.len() {
                if !needed.contains(module) || self.active.contains(module) {
                    continue;
                }
                let manifest = self.manifest(module);
                let ready = manifest
                    .requires
                    .iter()
                    .all(|requirement| self.provider(&self.active, requirement).is_some());
                if !ready {
                    waiting.get_or_insert(manifest.name);
                    continue;
                }
                if manifest.kind != Kind::Macro {
                    if let Err(reason) = runtime.start(manifest.name) {
                        self.stop_all(&was_active, runtime);
                        return Err(Error::Failed(manifest.name, reason));
                    }
                }
                self.active.insert(module);
                progressed = true;
            }
            match waiting {
                None => return Ok(()),
                Some(name) if !progressed => {
                    self.stop_all(&was_active, runtime);
                    return Err(Error::Cycle(name));
                }
                Some(_) => {}
            }
        }
    }

    /// Start every installed module whose activation is `boot`.  A failure
    /// is reported through `failed` and does not stop the others.
    pub fn activate(
        &mut self,
        runtime: &mut dyn Runtime,
        mut failed: impl FnMut(Error<'a>),
    ) {
        for index in 0..self.len() {
            if self.installed.contains(index)
                && self.manifest(index).activation == Activation::Boot
            {
                if let Err(error) = self.start(index, runtime) {
                    failed(error);
                }
            }
        }
    }

    /// An active module that would lose a requirement if `index` stopped.
    fn active_dependent(&self, index: usize) -> Option<&'a str> {
        let mut without = self.active;
        without.remove(index);
        (0..self.len())
            .filter(|&other| without.contains(other))
            .map(|other| self.manifest(other))
            .find(|manifest| {
                manifest.requires.iter().any(|requirement| {
                    self.satisfies(index, requirement)
                        && self.provider(&without, requirement).is_none()
                })
            })
            .map(|manifest| manifest.name)
    }

    pub fn stop(
        &mut self,
        index: usize,
        runtime: &mut dyn Runtime,
    ) -> Result<(), Error<'a>> {
        if !self.active.contains(index) {
            return Ok(());
        }
        let manifest = self.manifest(index);
        if let Some(by) = self.active_dependent(index) {
            return Err(Error::InUse(manifest.name, by));
        }
        if !manifest.unloadable {
            return Err(Error::NotUnloadable(manifest.name));
        }
        if manifest.kind != Kind::Macro {
            runtime
                .stop(manifest.name)
                .map_err(|reason| Error::Failed(manifest.name, reason))?;
        }
        self.active.remove(index);
        Ok(())
    }

    /// Stop, dependents first, every active module that is not in `keep`.
    /// Modules that cannot be unloaded stay active.
    fn stop_all(&mut self, keep: &Set, runtime: &mut dyn Runtime) {
        loop {
            let mut progressed = false;
            for module in 0..self.len() {
                if self.active.contains(module)
                    && !keep.contains(module)
                    && self.stop(module, runtime).is_ok()
                {
                    progressed = true;
                }
            }
            if !progressed {
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use super::*;
    use std::vec::Vec;

    #[test]
    fn a_catalog_only_grows_with_new_valid_names() {
        const A: &str = "nmod 1\nname a\nversion 1.0.0\nkind service\narch x\n";
        const B: &str = "nmod 1\nname b\nversion 1.0.0\nkind service\narch x\n";
        let environment = Environment {
            arch: "x",
            devices: &[],
            platform: &[],
        };
        let mut registry = Registry::new(&[A], environment).unwrap();
        assert!(registry.extend(&[B]).is_err());
        assert_eq!(registry.extend(&[A, A]), Err(Error::Duplicate("a")));
        assert_eq!(registry.extend(&[A, "junk"]), Err(Error::BadManifest(1)));
        registry.extend(&[A, B]).unwrap();
        assert_eq!(registry.find("b"), Some(1));
    }

    macro_rules! module {
        ($name:literal, $kind:literal, $($line:literal),*) => {
            concat!(
                "nmod 1\nname ", $name, "\nversion 1.0.0\nkind ", $kind,
                "\narch x86_64\nactivation boot\nunload safe\n", $($line, "\n",)*
            )
        };
    }

    const CATALOG: &[&str] = &[
        module!("net", "service", "provides net@1"),
        module!("tls", "service", "requires net>=1.0.0"),
        module!("http", "service", "requires tls"),
        module!("remote", "service", "requires cap:net@1"),
        module!("server", "macro", "requires http", "requires remote"),
        module!("browser", "service", "requires tls"),
        module!("desktop", "macro", "requires browser"),
        module!("nic", "driver", "match pci class=02", "provides nic@1"),
        module!("pinned", "service", "provides x@1"),
        module!("loop.a", "service", "requires loop.b"),
        module!("loop.b", "service", "requires loop.a"),
        module!("rival", "service", "conflicts net"),
        module!("future", "service", "requires net>=1.5.0"),
    ];

    #[derive(Default)]
    struct Log {
        events: Vec<std::string::String>,
        fail: Option<&'static str>,
    }

    impl Runtime for Log {
        fn start(&mut self, name: &str) -> Result<(), &'static str> {
            if self.fail == Some(name) {
                return Err("boom");
            }
            self.events.push(std::format!("+{name}"));
            Ok(())
        }

        fn stop(&mut self, name: &str) -> Result<(), &'static str> {
            self.events.push(std::format!("-{name}"));
            Ok(())
        }
    }

    fn registry(devices: &'static [Device]) -> Registry<'static> {
        Registry::new(
            CATALOG,
            Environment {
                arch: "x86_64",
                devices,
                platform: &[],
            },
        )
        .unwrap()
    }

    fn installed(registry: &Registry<'_>) -> Vec<std::string::String> {
        (0..registry.len())
            .filter(|&index| registry.is_installed(index))
            .map(|index| registry.manifest(index).name.into())
            .collect()
    }

    #[test]
    fn macros_share_components_and_keep_what_is_still_needed() {
        let mut registry = registry(&[]);
        let mut log = Log::default();
        let server = registry
            .install("server", Origin::User, Some(&mut log))
            .unwrap();
        assert_eq!(server, 5);
        // net and tls are already there: only browser and desktop are new.
        let desktop = registry
            .install("desktop", Origin::User, Some(&mut log))
            .unwrap();
        assert_eq!(desktop, 2);
        assert_eq!(log.events.iter().filter(|e| *e == "+net").count(), 1);

        assert_eq!(registry.remove("server", &mut log).unwrap(), 3);
        assert_eq!(installed(&registry), ["net", "tls", "browser", "desktop"]);
        assert!(log.events.contains(&"-http".into()));
        assert!(!log.events.contains(&"-tls".into()));

        assert_eq!(registry.remove("desktop", &mut log).unwrap(), 4);
        assert!(installed(&registry).is_empty());
        assert_eq!(registry.active_count(), 0);
    }

    #[test]
    fn dependencies_start_first_and_stop_last() {
        let mut registry = registry(&[]);
        let mut log = Log::default();
        registry
            .install("http", Origin::User, Some(&mut log))
            .unwrap();
        assert_eq!(log.events, ["+net", "+tls", "+http"]);
        let net = registry.find("net").unwrap();
        assert_eq!(registry.stop(net, &mut log), Err(Error::InUse("net", "tls")));
        log.events.clear();
        registry.remove("http", &mut log).unwrap();
        assert_eq!(log.events, ["-http", "-tls", "-net"]);
    }

    #[test]
    fn a_failed_start_rolls_the_install_back() {
        let mut registry = registry(&[]);
        let mut log = Log {
            fail: Some("http"),
            ..Log::default()
        };
        assert_eq!(
            registry.install("server", Origin::User, Some(&mut log)),
            Err(Error::Failed("http", "boom"))
        );
        assert!(installed(&registry).is_empty());
        assert_eq!(registry.active_count(), 0);
    }

    #[test]
    fn a_shared_dependency_cannot_be_removed_directly() {
        let mut registry = registry(&[]);
        let mut log = Log::default();
        registry
            .install("http", Origin::User, Some(&mut log))
            .unwrap();
        assert_eq!(
            registry.remove("tls", &mut log),
            Err(Error::RequiredBy("tls", "http"))
        );
        assert_eq!(
            registry.remove("desktop", &mut log),
            Err(Error::NotInstalled("desktop"))
        );
        assert_eq!(registry.remove("nope", &mut log), Err(Error::Unknown));
    }

    #[test]
    fn conflicts_versions_and_cycles_are_refused() {
        let mut registry = registry(&[]);
        let mut log = Log::default();
        assert_eq!(
            registry.install("future", Origin::User, Some(&mut log)),
            Err(Error::TooOld {
                module: "future",
                dependency: "net",
                found: Version::parse("1.0.0").unwrap(),
            })
        );
        assert_eq!(
            registry.install("loop.a", Origin::User, Some(&mut log)),
            Err(Error::Cycle("loop.a"))
        );
        assert!(installed(&registry).is_empty());
        registry
            .install("net", Origin::User, Some(&mut log))
            .unwrap();
        assert_eq!(
            registry.install("rival", Origin::User, Some(&mut log)),
            Err(Error::Conflict("rival", "net"))
        );
    }

    #[test]
    fn drivers_follow_the_hardware_and_are_pinned() {
        const CARD: &[Device] = &[Device {
            class: 0x02,
            ..Device::NONE
        }];
        let mut with = registry(CARD);
        with.detect().unwrap();
        assert_eq!(installed(&with), ["nic"]);
        assert_eq!(with.driver_for(&CARD[0]), Some("nic"));
        assert_eq!(
            with.remove("nic", &mut Log::default()),
            Err(Error::Pinned("nic", Origin::Hardware))
        );

        let mut without = registry(&[]);
        without.detect().unwrap();
        assert!(installed(&without).is_empty());
        assert_eq!(
            without.install("nic", Origin::User, None),
            Err(Error::NoHardware("nic"))
        );
    }

    #[test]
    fn invalid_catalogs_are_rejected() {
        let environment = Environment {
            arch: "x86_64",
            devices: &[],
            platform: &[],
        };
        let twice = [CATALOG[0], CATALOG[0]];
        assert_eq!(
            Registry::new(&twice, environment).err(),
            Some(Error::Duplicate("net"))
        );
        assert_eq!(
            Registry::new(&["nmod 9"], environment).err(),
            Some(Error::BadManifest(0))
        );
    }
}
