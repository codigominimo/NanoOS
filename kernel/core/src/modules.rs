//! Kernel side of module management: the built-in catalog, hardware
//! detection, the hooks that really start and stop each module and the `hw`,
//! `modules` and `module` shell commands.
//!
//! All module code is linked into the kernel image.  Installing a module
//! selects it in the running registry and activates it; no code is loaded from
//! disk.  On an installed disk the selection is saved and used on the next
//! boot.
//!
//! The registry is only touched by the boot path, before scheduling starts,
//! and afterwards by the shell task.

use core::ptr;

use nano_module::manifest::Kind;
use nano_module::pci::{self, Device};
use nano_module::registry::{Environment, Error, Origin, Registry, Runtime};

use crate::{ata, heap, println, store};

/// Manifests embedded in the image.  Order decides which provider of a
/// capability is preferred and the order of `modules`.
static CATALOG: &[&str] = &[
    include_str!("../../../modules/base.platform.nmod"),
    include_str!("../../../modules/base.video.nmod"),
    include_str!("../../../modules/drv.ps2-input.nmod"),
    include_str!("../../../modules/drv.ata-pio.nmod"),
    include_str!("../../../modules/core.store.nmod"),
    include_str!("../../../modules/desktop.windows.nmod"),
    include_str!("../../../modules/desktop.nmod"),
];

/// The built-in manifests followed by those of local packages.
#[cfg(target_arch = "x86_64")]
const MAX_CATALOG: usize = 16;
#[cfg(target_arch = "x86_64")]
static mut FULL_CATALOG: [&str; MAX_CATALOG] = [""; MAX_CATALOG];

const MAX_DEVICES: usize = 32;
const MAX_PLATFORM: usize = 3;

static mut DEVICES: [Device; MAX_DEVICES] = [Device::NONE; MAX_DEVICES];
static mut DEVICE_COUNT: usize = 0;
static mut PLATFORM: [&str; MAX_PLATFORM] = [""; MAX_PLATFORM];
static mut REGISTRY: Option<Registry<'static>> = None;

const ARCH: &str = if cfg!(target_arch = "x86_64") {
    "x86_64"
} else {
    "i686"
};

fn registry() -> Option<&'static mut Registry<'static>> {
    unsafe { (*ptr::addr_of_mut!(REGISTRY)).as_mut() }
}

fn devices() -> &'static [Device] {
    unsafe {
        let count = *ptr::addr_of!(DEVICE_COUNT);
        core::slice::from_raw_parts(ptr::addr_of!(DEVICES).cast::<Device>(), count)
    }
}

/// Whether the named module is running.
pub fn active(name: &str) -> bool {
    registry().is_some_and(|registry| {
        registry
            .find(name)
            .is_some_and(|index| registry.is_active(index))
    })
}

/// Scan the machine and select base, driver and core modules.  Nothing is
/// started until [`activate`].  `boot_framebuffer` says whether the
/// bootloader handed over a usable framebuffer.
pub fn detect(boot_framebuffer: bool) {
    let platform = unsafe { &mut *ptr::addr_of_mut!(PLATFORM) };
    let mut platform_count = 0;
    let mut add = |name| {
        platform[platform_count] = name;
        platform_count += 1;
    };
    add("pc");
    // An absent 8042 floats its status port high.
    if unsafe { crate::port::inb(0x64) } != 0xFF {
        add("i8042");
    }
    if boot_framebuffer {
        add("bootfb");
    }

    let scan = unsafe {
        let devices = &mut *ptr::addr_of_mut!(DEVICES);
        let scan = pci::scan(&mut crate::pci::PortConfig, devices);
        *ptr::addr_of_mut!(DEVICE_COUNT) = scan.found;
        scan
    };
    println!(
        "  PCI         : {} functions{}",
        scan.found,
        if scan.truncated { " (list truncated)" } else { "" }
    );

    let environment = Environment {
        arch: ARCH,
        devices: devices(),
        platform: &unsafe { &*ptr::addr_of!(PLATFORM) }[..platform_count],
    };
    let mut new = match Registry::new(CATALOG, environment) {
        Ok(registry) => registry,
        Err(error) => {
            println!("  [ERROR] module catalog: {}", error);
            return;
        }
    };
    if let Err(error) = new.detect() {
        println!("  [ERROR] module selection: {}", error);
    }
    println!(
        "  Modules     : {} of {} selected for this machine",
        new.installed_count(),
        new.len()
    );
    unsafe {
        *ptr::addr_of_mut!(REGISTRY) = Some(new);
    }
}

/// Start the selected modules, then install the macromodules named by
/// `nano.macros=a,b` on the kernel command line.
pub fn activate(command_line: &str) {
    let Some(registry) = registry() else {
        return;
    };
    let mut runtime = KernelRuntime;
    registry.activate(&mut runtime, |error| println!("  [WARN] {}", error));
    // The disk driver is up now; the saved selection may name a package.
    add_packages(registry);

    let mut saved = [0; 512];
    let macros = match crate::installer::load_selection(&mut saved) {
        Some(saved) => {
            println!("  Selection   : saved on disk");
            saved
        }
        None => command_line
            .split_ascii_whitespace()
            .find_map(|word| word.strip_prefix("nano.macros="))
            .unwrap_or(""),
    };
    for name in macros.split(',').filter(|name| !name.is_empty()) {
        match registry.install(name, Origin::Profile, Some(&mut runtime)) {
            Ok(added) => println!("  Profile     : {} ({} modules)", name, added),
            Err(error) => println!("  [WARN] profile '{}': {}", name, error),
        }
    }
    println!(
        "  Modules     : {} installed, {} active",
        registry.installed_count(),
        registry.active_count()
    );
}

#[cfg(target_arch = "x86_64")]
fn add_packages(registry: &mut Registry<'static>) {
    let mut length = CATALOG.len();
    // Only this boot-time function writes the array, and only past the part
    // the registry already borrows.
    let full = ptr::addr_of_mut!(FULL_CATALOG).cast::<&'static str>();
    for (index, &text) in CATALOG.iter().enumerate() {
        unsafe { full.add(index).write(text) };
    }
    crate::packages::scan(|manifest| {
        if length == MAX_CATALOG {
            return;
        }
        let grown = unsafe {
            full.add(length).write(manifest);
            core::slice::from_raw_parts(full, length + 1)
        };
        match registry.extend(grown) {
            Ok(()) => length += 1,
            Err(error) => println!("  [WARN] package refused: {}", error),
        }
    });
}

#[cfg(not(target_arch = "x86_64"))]
fn add_packages(_registry: &mut Registry<'static>) {}

/// The modules chosen by the boot profile or the user, comma separated.
/// None if the list does not fit in uffer.
pub fn selection(buffer: &mut [u8]) -> Option<&str> {
    let registry = registry()?;
    let mut length = 0;
    for index in 0..registry.len() {
        if registry.is_installed(index)
            && matches!(registry.origin(index), Origin::Profile | Origin::User)
        {
            let name = registry.manifest(index).name.as_bytes();
            let comma = usize::from(length > 0);
            let slot = buffer.get_mut(length..length + comma + name.len())?;
            slot[..comma].fill(b',');
            slot[comma..].copy_from_slice(name);
            length += comma + name.len();
        }
    }
    core::str::from_utf8(&buffer[..length]).ok()
}

/// Keep an installed disk in step with the running selection.
fn persist() {
    if !crate::installer::installed() {
        return;
    }
    let mut buffer = [0; 512];
    let result = selection(&mut buffer)
        .ok_or("selection too long")
        .and_then(crate::installer::save_selection);
    match result {
        Ok(()) => println!("  Selection saved to disk"),
        Err(error) => println!("  [WARN] selection not saved: {}", error),
    }
}

struct KernelRuntime;

impl Runtime for KernelRuntime {
    fn start(&mut self, name: &str) -> Result<(), &'static str> {
        match name {
            // Initialised unconditionally by the boot path; the registry only
            // records them.  Their manifests say `unload never`.
            "base.platform" | "base.video" | "drv.ps2-input" => Ok(()),
            "drv.ata-pio" => {
                ata::set_enabled(true);
                Ok(())
            }
            "core.store" => {
                store::set_enabled(true);
                Ok(())
            }
            "desktop.windows" => desktop::start(),
            #[cfg(target_arch = "x86_64")]
            _ => crate::packages::start(name),
            #[cfg(not(target_arch = "x86_64"))]
            _ => Err("no code for this module in the image"),
        }
    }

    fn stop(&mut self, name: &str) -> Result<(), &'static str> {
        match name {
            "drv.ata-pio" => {
                ata::set_enabled(false);
                Ok(())
            }
            "core.store" => {
                store::set_enabled(false);
                Ok(())
            }
            "desktop.windows" => desktop::stop(),
            #[cfg(target_arch = "x86_64")]
            _ => crate::packages::stop(name),
            #[cfg(not(target_arch = "x86_64"))]
            _ => Err("module has no stop routine"),
        }
    }
}

#[cfg(target_arch = "x86_64")]
mod desktop {
    //! The window task, stopped cooperatively so it never exits while holding
    //! the draw lock.

    use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use crate::task;

    static RUN: AtomicBool = AtomicBool::new(false);
    static SLOT: AtomicUsize = AtomicUsize::new(usize::MAX);

    /// Drain pointer/key events every tick, recompose the status windows ten
    /// times a second and leave the CPU to the idle task in between.
    fn entry() {
        let mut ticks = 0u32;
        while RUN.load(Ordering::Acquire) {
            task::sleep_ticks(1);
            crate::desktop::poll_input();
            ticks = ticks.wrapping_add(1);
            if ticks % 10 == 0 {
                crate::desktop::refresh();
            }
        }
    }

    pub fn start() -> Result<(), &'static str> {
        crate::desktop::load()?;
        RUN.store(true, Ordering::Release);
        let Some(slot) = task::spawn("gui", entry) else {
            crate::desktop::unload();
            return Err("no free task slot or stack memory");
        };
        SLOT.store(slot, Ordering::Release);
        Ok(())
    }

    pub fn stop() -> Result<(), &'static str> {
        let slot = SLOT.load(Ordering::Acquire);
        RUN.store(false, Ordering::Release);
        if !task::join(slot, 200) || !task::reap(slot) {
            return Err("the window task did not exit");
        }
        SLOT.store(usize::MAX, Ordering::Release);
        crate::desktop::unload();
        Ok(())
    }
}

#[cfg(not(target_arch = "x86_64"))]
mod desktop {
    pub fn start() -> Result<(), &'static str> {
        Err("no framebuffer desktop on this architecture")
    }

    pub fn stop() -> Result<(), &'static str> {
        Ok(())
    }
}

/// The `hw` command: every detected device, its driver and what has none.
pub fn print_hardware() {
    let Some(registry) = registry() else {
        println!("  Module registry unavailable");
        return;
    };
    println!();
    println!("Detected hardware");
    println!("------------------------------------------------------------");
    let mut unsupported = 0;
    let mut unsupported_storage = false;
    for device in devices() {
        let driver = registry.driver_for(device);
        if driver.is_none() {
            unsupported += 1;
            unsupported_storage |= device.class == 0x01;
        }
        println!(
            "  {:02x}:{:02x}.{} {:04x}:{:04x} {:02x}{:02x} {:<22} {}",
            device.bus,
            device.device,
            device.function,
            device.vendor,
            device.id,
            device.class,
            device.subclass,
            device.class_name(),
            driver.unwrap_or("unsupported")
        );
    }
    println!("  Platform    : {}", Joined(registry.environment().platform));
    println!("  Unsupported : {} PCI function(s)", unsupported);
    if unsupported_storage {
        println!("  Recovery    : a storage controller has no driver; the system keeps running from RAM with the serial shell, and its disks are unavailable");
    }
}

struct Joined<'a>(&'a [&'a str]);

impl core::fmt::Display for Joined<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        for (index, item) in self.0.iter().enumerate() {
            if index > 0 {
                f.write_str(" ")?;
            }
            f.write_str(item)?;
        }
        Ok(())
    }
}

fn state(registry: &Registry<'_>, index: usize) -> &'static str {
    if registry.is_active(index) {
        "active"
    } else if registry.is_installed(index) {
        "installed"
    } else {
        "available"
    }
}

/// The `modules` command.
pub fn print_modules() {
    let Some(registry) = registry() else {
        println!("  Module registry unavailable");
        return;
    };
    println!();
    println!("Modules");
    println!("------------------------------------------------------------");
    println!(
        "  {:<16} {:<7} {:<7} {:<10} {}",
        "Name", "Version", "Kind", "State", "Selected by"
    );
    for index in 0..registry.len() {
        let manifest = registry.manifest(index);
        let version = manifest.version;
        println!(
            "  {:<16} {}.{}.{}   {:<7} {:<10} {}",
            manifest.name,
            version.major,
            version.minor,
            version.patch,
            manifest.kind.name(),
            state(registry, index),
            if registry.is_installed(index) {
                registry.origin(index).name()
            } else {
                "-"
            }
        );
    }
    println!(
        "  Total: {} in catalog, {} installed, {} active; heap used {} B",
        registry.len(),
        registry.installed_count(),
        registry.active_count(),
        heap::stats().used
    );
}

fn print_info(registry: &Registry<'_>, index: usize) {
    let manifest = registry.manifest(index);
    println!("  {} - {}", manifest.name, manifest.summary);
    println!(
        "  Kind {}, {}, unload {}, declared budget {} KiB",
        manifest.kind.name(),
        state(registry, index),
        if manifest.unloadable { "safe" } else { "never" },
        manifest.memory_kib
    );
    for capability in manifest.provides.iter() {
        println!("  Provides    : {}", capability);
    }
    for requirement in manifest.requires.iter() {
        use nano_module::manifest::Requirement;
        match requirement {
            Requirement::Capability(name) => println!("  Requires    : cap:{}", name),
            Requirement::Module { name, minimum: None } => println!("  Requires    : {}", name),
            Requirement::Module {
                name,
                minimum: Some(v),
            } => println!("  Requires    : {}>={}.{}.{}", name, v.major, v.minor, v.patch),
        }
    }
}

/// The `module <info|install|remove|start|stop> NAME` command.
pub fn command<'a>(mut words: impl Iterator<Item = &'a str>) {
    const USAGE: &str = "  Usage: module info|install|remove|start|stop NAME";
    let (Some(verb), Some(name), None) = (words.next(), words.next(), words.next()) else {
        println!("{}", USAGE);
        return;
    };
    let Some(registry) = registry() else {
        println!("  Module registry unavailable");
        return;
    };
    let Some(index) = registry.find(name) else {
        println!("  module {} {}: no such module", verb, name);
        return;
    };
    let mut runtime = KernelRuntime;
    let used = heap::stats().used;
    let result: Result<(), Error<'_>> = match verb {
        "info" => {
            print_info(registry, index);
            return;
        }
        "install" => {
            let before = registry.installed_count();
            registry
                .install(name, Origin::User, Some(&mut runtime))
                .map(|_| {
                    println!(
                        "  {} module(s) newly installed",
                        registry.installed_count() - before
                    )
                })
        }
        "remove" => registry
            .remove(name, &mut runtime)
            .map(|removed| println!("  {} module(s) removed", removed)),
        "start" => registry.start(index, &mut runtime),
        "stop" => {
            if registry.manifest(index).kind == Kind::Macro {
                println!("  '{}' is a macro; remove it or stop its modules", name);
                return;
            }
            registry.stop(index, &mut runtime)
        }
        _ => {
            println!("{}", USAGE);
            return;
        }
    };
    let after = heap::stats().used;
    if result.is_ok() && matches!(verb, "install" | "remove") {
        persist();
    }
    match result {
        Ok(()) => println!(
            "  module {} {}: ok, heap used {} -> {} B",
            verb, name, used, after
        ),
        Err(error) => println!("  module {} {}: refused: {}", verb, name, error),
    }
}
