//! Module manifest, format version 1.
//!
//! A manifest is a small text document.  The first line is `nmod 1`; every
//! other line is `key value...`, and `#` starts a comment.  Parsing borrows
//! from the text, so an installed module costs no heap: only the text itself
//! and the few state bytes kept by the registry.
//!
//! ```text
//! nmod 1
//! name core.store
//! version 0.1.0
//! kind core
//! arch i686 x86_64
//! activation boot
//! unload safe
//! provides snapshot@1
//! requires cap:block@1
//! memory 1
//! summary Named persistent snapshots
//! ```

/// Format version understood by this parser.
pub const FORMAT_VERSION: &str = "1";

/// Most `provides`, `requires`, `conflicts` or `match` lines per manifest.
pub const MAX_ITEMS: usize = 8;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    /// Part of Nano Base; cannot be removed.
    Base,
    /// Hardware driver, installed when its `match` rules hit a device.
    Driver,
    /// Common capability, installed by default when its requirements exist.
    Core,
    /// Optional capability.
    Service,
    /// Declarative set of requirements (Server, Desktop, AI, ...).
    Macro,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::Base => "base",
            Kind::Driver => "driver",
            Kind::Core => "core",
            Kind::Service => "service",
            Kind::Macro => "macro",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Activation {
    /// Started as soon as it is installed.
    Boot,
    /// Started only when a dependent starts or the user asks.
    Demand,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub struct Version {
    pub major: u16,
    pub minor: u16,
    pub patch: u16,
}

impl Version {
    pub fn parse(text: &str) -> Option<Self> {
        let mut parts = text.split('.');
        let mut next = || -> Option<u16> {
            let part = parts.next()?;
            if part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_digit()) {
                return None;
            }
            part.parse().ok()
        };
        let version = Version {
            major: next()?,
            minor: next()?,
            patch: next()?,
        };
        if parts.next().is_some() {
            return None;
        }
        Some(version)
    }

    /// Whether `self` satisfies a `>=minimum` requirement: same major version
    /// (a new major breaks the contract) and not older.
    pub fn satisfies(self, minimum: Version) -> bool {
        self.major == minimum.major && self >= minimum
    }
}

/// What one `requires` line asks for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Requirement<'a> {
    /// `name` or `name>=1.2.0`.
    Module {
        name: &'a str,
        minimum: Option<Version>,
    },
    /// `cap:interface@version`, satisfied by any module providing it.
    Capability(&'a str),
}

/// One hardware match rule.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Match<'a> {
    /// PCI class and subclass; `None` matches any subclass.
    PciClass(u8, Option<u8>),
    /// PCI vendor and device identifiers.
    PciId(u16, u16),
    /// A fixed platform device reported by the kernel, such as `i8042`.
    Platform(&'a str),
}

/// A fixed-capacity list used for the repeatable manifest keys.
#[derive(Clone, Copy, Debug)]
pub struct List<T> {
    items: [Option<T>; MAX_ITEMS],
}

impl<T: Copy> List<T> {
    const fn new() -> Self {
        Self {
            items: [None; MAX_ITEMS],
        }
    }

    fn push(&mut self, value: T) -> Result<(), Error> {
        for slot in self.items.iter_mut() {
            if slot.is_none() {
                *slot = Some(value);
                return Ok(());
            }
        }
        Err(Error::TooMany)
    }

    pub fn iter(&self) -> impl Iterator<Item = T> + '_ {
        self.items.iter().filter_map(|item| *item)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Manifest<'a> {
    pub name: &'a str,
    pub version: Version,
    pub kind: Kind,
    arch: &'a str,
    pub activation: Activation,
    /// False for `unload never`: once started it stays until reboot.
    pub unloadable: bool,
    pub provides: List<&'a str>,
    pub requires: List<Requirement<'a>>,
    pub conflicts: List<&'a str>,
    pub matches: List<Match<'a>>,
    /// Declared run-time memory budget in KiB.
    pub memory_kib: u32,
    pub summary: &'a str,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error {
    /// The first line is not `nmod 1`.
    Format,
    /// `name`, `version`, `kind` or `arch` is absent.
    Missing,
    /// A line has an unknown key or an invalid value.
    Line(usize),
    /// A repeatable key appears more than [`MAX_ITEMS`] times.
    TooMany,
}

pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 32
        && name.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'.' || byte == b'-'
        })
}

fn hex(text: &str, digits: usize) -> Option<u32> {
    if text.len() != digits || !text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    u32::from_str_radix(text, 16).ok()
}

fn parse_requirement(text: &str) -> Option<Requirement<'_>> {
    if let Some(capability) = text.strip_prefix("cap:") {
        return (!capability.is_empty()).then_some(Requirement::Capability(capability));
    }
    match text.split_once(">=") {
        Some((name, version)) => Some(Requirement::Module {
            name: valid_name(name).then_some(name)?,
            minimum: Some(Version::parse(version)?),
        }),
        None => valid_name(text).then_some(Requirement::Module {
            name: text,
            minimum: None,
        }),
    }
}

fn parse_match(value: &str) -> Option<Match<'_>> {
    let (bus, rule) = value.split_once(' ')?;
    match bus {
        "platform" => valid_name(rule).then_some(Match::Platform(rule)),
        "pci" => {
            if let Some(class) = rule.strip_prefix("class=") {
                match class.len() {
                    2 => Some(Match::PciClass(hex(class, 2)? as u8, None)),
                    4 => {
                        let value = hex(class, 4)?;
                        Some(Match::PciClass((value >> 8) as u8, Some(value as u8)))
                    }
                    _ => None,
                }
            } else {
                let (vendor, device) = rule.strip_prefix("id=")?.split_once(':')?;
                Some(Match::PciId(hex(vendor, 4)? as u16, hex(device, 4)? as u16))
            }
        }
        _ => None,
    }
}

impl<'a> Manifest<'a> {
    /// Whether the module may be installed on `architecture`.
    pub fn supports(&self, architecture: &str) -> bool {
        self.arch
            .split_ascii_whitespace()
            .any(|entry| entry == architecture)
    }

    pub fn parse(text: &'a str) -> Result<Self, Error> {
        let mut lines = text.lines().enumerate().filter_map(|(index, line)| {
            let line = line.split('#').next().unwrap_or("").trim();
            (!line.is_empty()).then_some((index + 1, line))
        });
        match lines.next() {
            Some((_, first)) if first.strip_prefix("nmod ") == Some(FORMAT_VERSION) => {}
            _ => return Err(Error::Format),
        }

        let mut name = None;
        let mut version = None;
        let mut kind = None;
        let mut arch = None;
        let mut manifest = Manifest {
            name: "",
            version: Version {
                major: 0,
                minor: 0,
                patch: 0,
            },
            kind: Kind::Service,
            arch: "",
            activation: Activation::Demand,
            unloadable: false,
            provides: List::new(),
            requires: List::new(),
            conflicts: List::new(),
            matches: List::new(),
            memory_kib: 0,
            summary: "",
        };

        for (number, line) in lines {
            let bad = Error::Line(number);
            let (key, value) = line.split_once(' ').ok_or(bad)?;
            let value = value.trim();
            match key {
                "name" => name = Some(valid_name(value).then_some(value).ok_or(bad)?),
                "version" => version = Some(Version::parse(value).ok_or(bad)?),
                "kind" => {
                    kind = Some(match value {
                        "base" => Kind::Base,
                        "driver" => Kind::Driver,
                        "core" => Kind::Core,
                        "service" => Kind::Service,
                        "macro" => Kind::Macro,
                        _ => return Err(bad),
                    })
                }
                "arch" => arch = Some(value),
                "activation" => {
                    manifest.activation = match value {
                        "boot" => Activation::Boot,
                        "demand" => Activation::Demand,
                        _ => return Err(bad),
                    }
                }
                "unload" => {
                    manifest.unloadable = match value {
                        "safe" => true,
                        "never" => false,
                        _ => return Err(bad),
                    }
                }
                "provides" => manifest.provides.push(value)?,
                "requires" => manifest
                    .requires
                    .push(parse_requirement(value).ok_or(bad)?)?,
                "conflicts" => manifest
                    .conflicts
                    .push(valid_name(value).then_some(value).ok_or(bad)?)?,
                "match" => manifest.matches.push(parse_match(value).ok_or(bad)?)?,
                "memory" => manifest.memory_kib = value.parse().map_err(|_| bad)?,
                "summary" => manifest.summary = value,
                _ => return Err(bad),
            }
        }

        manifest.name = name.ok_or(Error::Missing)?;
        manifest.version = version.ok_or(Error::Missing)?;
        manifest.kind = kind.ok_or(Error::Missing)?;
        manifest.arch = arch.ok_or(Error::Missing)?;
        Ok(manifest)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: &str = "# comment\nnmod 1\nname drv.x\nversion 1.2.3\nkind driver\narch i686 x86_64\n\
        activation boot\nunload safe\nprovides block@1\nrequires base.platform>=1.0.0\n\
        requires cap:pci@1\nmatch pci class=0101\nmatch pci id=8086:7010\nmatch platform i8042\n\
        memory 8 # trailing comment\nsummary A driver\n";

    #[test]
    fn parses_every_key() {
        let manifest = Manifest::parse(GOOD).unwrap();
        assert_eq!(manifest.name, "drv.x");
        assert_eq!(manifest.kind, Kind::Driver);
        assert!(manifest.supports("x86_64"));
        assert!(!manifest.supports("x86"));
        assert!(manifest.unloadable);
        assert_eq!(manifest.memory_kib, 8);
        assert_eq!(manifest.summary, "A driver");
        assert_eq!(manifest.requires.iter().count(), 2);
        let mut matches = manifest.matches.iter();
        assert_eq!(matches.next(), Some(Match::PciClass(1, Some(1))));
        assert_eq!(matches.next(), Some(Match::PciId(0x8086, 0x7010)));
        assert_eq!(matches.next(), Some(Match::Platform("i8042")));
    }

    #[test]
    fn rejects_bad_documents() {
        assert_eq!(Manifest::parse("").unwrap_err(), Error::Format);
        assert_eq!(Manifest::parse("nmod 2\n").unwrap_err(), Error::Format);
        assert_eq!(Manifest::parse("nmod 1\nname a\n").unwrap_err(), Error::Missing);
        assert_eq!(
            Manifest::parse("nmod 1\ncolour blue\n").unwrap_err(),
            Error::Line(2)
        );
        assert_eq!(
            Manifest::parse("nmod 1\nmatch pci class=1\n").unwrap_err(),
            Error::Line(2)
        );
        assert_eq!(
            Manifest::parse("nmod 1\nrequires a>=1.0\n").unwrap_err(),
            Error::Line(2)
        );
    }

    #[test]
    fn version_requirements_stop_at_the_next_major() {
        let minimum = Version::parse("1.2.0").unwrap();
        assert!(Version::parse("1.2.0").unwrap().satisfies(minimum));
        assert!(Version::parse("1.9.4").unwrap().satisfies(minimum));
        assert!(!Version::parse("1.1.9").unwrap().satisfies(minimum));
        assert!(!Version::parse("2.0.0").unwrap().satisfies(minimum));
        assert!(Version::parse("1.2").is_none());
        assert!(Version::parse("+1.2.3").is_none());
    }
}
