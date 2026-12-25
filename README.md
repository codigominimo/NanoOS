# Nano OS

Sistema operativo propio, mínimo y modular, escrito en Rust. Arranca sobre el
hardware sin Linux, libc ni entorno alojado: cada kernel es una imagen ELF
`no_std` que el firmware carga mediante un cargador de arranque pequeño
(Limine).

Es un proyecto en desarrollo que hoy se prueba **solo en QEMU**. No está listo
para hardware real ni para datos que importen.

## Contenido

- [Principios](#principios)
- [Ediciones](#ediciones)
- [Qué hace hoy](#qué-hace-hoy)
- [Módulos](#módulos)
- [Requisitos](#requisitos)
- [Inicio rápido](#inicio-rápido)
- [Instalar en un disco](#instalar-en-un-disco)
- [Consola](#consola)
- [Pruebas](#pruebas)
- [Estructura del repositorio](#estructura-del-repositorio)
- [Tamaños medidos](#tamaños-medidos)
- [Hoja de ruta](#hoja-de-ruta)
- [Limitaciones](#limitaciones)

## Principios

- **Base pequeña.** Las capacidades se añaden como módulos según el equipo y el
  uso, en lugar de venir todas fijas.
- **Sin dependencias externas.** No hay crates de terceros; hasta las imágenes
  ISO y FAT16 las genera una herramienta propia. Solo se incluyen los binarios
  del cargador Limine.
- **Modelo híbrido.** Los servicios tienden a ser procesos; los controladores se
  quedan en el kernel cuando está justificado.
- **Medir antes de afirmar.** Tamaños, memoria y arranque se comprueban en
  ejecución, y cada capacidad tiene pruebas automáticas.

## Ediciones

| | Legacy | Modern |
|---|---|---|
| Arquitectura | i686, 32 bits | x86-64 |
| Arranque | BIOS (Multiboot2) | BIOS y UEFI (protocolo Limine) |
| Pantalla | Texto VGA | Framebuffer lineal, con escritorio opcional |
| Paginación | PAE | 4 niveles |
| Imagen | `NanoOS-Legacy.iso` | `NanoOS-Modern.iso`, `NanoOS-Installer.iso` |
| Instalación en disco | No | Sí (el disco instalado arranca por UEFI) |
| Módulos cargables | No | Sí |

Las dos comparten el núcleo (`kernel/core`), la consola y las llamadas al
sistema.

## Qué hace hoy

**Kernel**

- Gestor de marcos de 4 KiB, paginación y heap del kernel.
- Interrupciones con PIC/PIT o APIC/IOAPIC y temporizador a 100 Hz.
- Planificador round-robin con tareas, colas de espera, temporizadores, mutex
  con suspensión y recogida de procesos huérfanos.
- Consola serie COM1 (115200 8N1), que es el canal de diagnóstico de referencia.

**Procesos en modo usuario**

- Programas ELF en anillo 3 con protección W^X, pila no ejecutable y página de
  guarda.
- 54 llamadas al sistema por `int 0x80`: `spawn`, `fork`, `exec`, `wait`,
  archivos, descriptores compartidos, `dup`/`fcntl`, tuberías anónimas,
  `poll`, `epoll`, `select` y `brk`.

**Archivos y persistencia**

- Initrd de solo lectura con los programas incluidos.
- Sistema de archivos en memoria (`tmpfs`) con directorios, permisos, montajes e
  instantáneas.
- Almacén persistente de instantáneas con nombre en disco ATA, con CRC32 y
  superbloque de respaldo.

**Dispositivos e interfaz**

- Detección de hardware PCI.
- Teclado y ratón PS/2, reloj de tiempo real.
- Disco ATA (PIO, canal primario, maestro).
- Escritorio con ventanas, puntero, foco y editor de línea (solo Modern).

## Módulos

El kernel elige los módulos según el hardware que encuentra. Cada uno se
describe con un manifiesto de texto (`modules/*.nmod`) que declara versión,
arquitecturas, dependencias, capacidades que ofrece y requiere, y si puede
descargarse.

| Módulo | Tipo | Función |
|---|---|---|
| `base.platform` | base | Interrupciones, temporizador, memoria y puentes PCI |
| `base.video` | base | Consola de arranque |
| `drv.ps2-input` | controlador | Teclado y ratón PS/2 |
| `drv.ata-pio` | controlador | Disco ATA |
| `core.store` | núcleo | Instantáneas persistentes |
| `desktop.windows` | servicio | Ventanas y puntero sobre el framebuffer |
| `desktop` | macromódulo | Perfil de escritorio gráfico |

```text
nano> hw
nano> modules
nano> module info desktop
nano> module remove desktop
nano> module install desktop
```

El perfil inicial se elige en la línea de órdenes del kernel
(`nano.macros=desktop`). En un disco instalado, la selección se guarda y se
mantiene entre reinicios.

`desktop.windows` es el único módulo cuyo código vive **fuera de la imagen del
kernel**: está en `DESKTOP.NKO`, se carga al activarlo y se libera al quitarlo.
Habla con el kernel mediante una ABI versionada (`kernel/module/src/abi.rs`). El
resto de módulos siguen enlazados en el kernel.

El kernel solo carga módulos con una firma Ed25519 válida. La primera
compilación genera una clave de desarrollo en `keys/` (fuera de git); un kernel
solo acepta los módulos firmados con la clave con la que se compiló.

### Paquetes locales

Un paquete (`.npk`) añade un módulo `tool.*` que no viene en la imagen. Va
firmado y se copia a un disco ya instalado:

```powershell
target\release\nano-image-builder.exe add-package $disk dist\packages\tool.crc32.npk
```

```text
nano> module install tool.crc32
nano> run tool.crc32 123456789
```

## Requisitos

- Windows 10/11 con PowerShell 5.1 o posterior (el anfitrión probado).
- [Rustup](https://rustup.rs). La herramienta fijada en `rust-toolchain.toml`
  (`nightly-2026-12-01` con `rust-src`) se instala sola.
- QEMU 9 o posterior (probado con 11.1.0).

No hace falta compilador cruzado, GRUB, xorriso ni otras utilidades de imagen.

QEMU se busca en este orden: `-QemuDir`, `$env:QEMU_DIR`,
`%USERPROFILE%\scoop\apps\qemu\current`, `C:\Program Files\qemu` y `PATH`.

## Inicio rápido

Compilar los kernels, los programas, el módulo y las ISO (quedan en `dist/`):

```powershell
powershell -ExecutionPolicy Bypass -File scripts/build.ps1
```

Arrancar Modern con BIOS:

```powershell
powershell -ExecutionPolicy Bypass -File scripts/run-qemu.ps1 -Edition modern
```

Arrancar Modern con UEFI:

```powershell
powershell -ExecutionPolicy Bypass -File scripts/run-qemu.ps1 -Edition modern -Firmware uefi
```

Arrancar Legacy:

```powershell
powershell -ExecutionPolicy Bypass -File scripts/run-qemu.ps1 -Edition legacy
```

La consola serie queda conectada al terminal desde el que se lanza; también se
puede escribir en la ventana de QEMU.

Para probar la persistencia, crea un disco vacío de 2 MiB:

```powershell
$disk = "$env:TEMP\nano-os-disk.img"; $f = [IO.File]::Create($disk); $f.SetLength(2MB); $f.Close()
```

Y arranca con él:

```powershell
powershell -ExecutionPolicy Bypass -File scripts/run-qemu.ps1 -Edition modern -DiskPath $disk
```

```text
nano> store format
nano> tmpfs write /notas hola
nano> store save primera
nano> store list
```

Tras reiniciar con el mismo disco, `store load primera` recupera los archivos.

## Instalar en un disco

> `install disk erase` **borra el disco**. Usa una imagen de prueba.

Crea un disco de 32 MiB (el mínimo son 20 MiB):

```powershell
$disk = "$env:TEMP\nano-os-instalado.img"; $f = [IO.File]::Create($disk); $f.SetLength(32MB); $f.Close()
```

Arranca el instalador:

```powershell
powershell -ExecutionPolicy Bypass -File scripts/run-qemu.ps1 -Edition modern -Installer -DiskPath $disk
```

En la consola, ejecuta `install disk erase`. Después arranca solo desde el
disco:

```powershell
powershell -ExecutionPolicy Bypass -File scripts/run-qemu.ps1 -Edition modern -Firmware uefi -NoCdrom -DiskPath $disk
```

El disco queda con una partición de arranque FAT16 y una de datos que contiene
el almacén, la selección de módulos, el archivo del escritorio y los paquetes.

### Actualizar y volver atrás

El disco tiene sitio para dos sistemas. Arrancando el instalador de una versión
nueva, `install disk update` la escribe junto a la actual y la activa,
**conservando los datos**. Si no convence, `install rollback` vuelve a la
anterior (desde el propio sistema o desde el instalador) e `install status`
muestra cuál está activa. La vuelta atrás es manual.

## Consola

| Grupo | Órdenes |
|---|---|
| Sistema | `help`, `info`, `cpu`, `mem`, `frames`, `paging`, `heap`, `tasks`, `clock`, `uptime`, `ticks` |
| Hardware y módulos | `hw`, `modules`, `module info\|install\|remove\|start\|stop NOMBRE`, `install disk erase\|update`, `install status\|rollback` |
| Entrada y pantalla | `display`, `keyboard`, `input`, `mouse`, `gui` |
| Archivos | `ramfs`, `tmpfs [status\|write RUTA TEXTO\|read RUTA\|rm RUTA]`, `mounts`, `snapshot [status\|save\|restore\|discard]` |
| Persistencia | `store [status\|list\|format\|save N\|load N\|verify N\|delete N]` |
| Paquetes | `run NOMBRE TEXTO` |
| Pruebas y control | `user`, `selftest`, `alloc`, `yield`, `sleep`, `exit` |

## Pruebas

Batería completa (compila y arranca QEMU sin ventana):

```powershell
powershell -ExecutionPolicy Bypass -File scripts/test.ps1
```

Recorre las dos ediciones con BIOS y UEFI: autodiagnóstico del kernel, teclado y
ratón, gestión de módulos, persistencia entre reinicios, discos dañados,
instalación y arranque desde el disco instalado, y rechazo de un módulo
alterado. Con `-SkipBuild` usa las ISO ya compiladas.

Pruebas que se ejecutan en el anfitrión:

```powershell
cargo test -p nano-module -p nano-image-builder --release
```

## Estructura del repositorio

| Ruta | Contenido |
|---|---|
| `kernel/core/` | Núcleo: memoria, interrupciones, tareas, procesos, archivos, controladores y cargador de módulos |
| `kernel/legacy/`, `kernel/modern/` | Punto de entrada de cada edición |
| `kernel/module/` | Manifiestos, registro de módulos, ABI y formatos; portable y probado en el anfitrión |
| `kernel/desktop/` | Gestor de ventanas, compilado como módulo cargable |
| `kernel/tool-crc32/` | Herramienta de ejemplo que se distribuye como paquete |
| `kernel/user/` | Programas de anillo 3 |
| `modules/` | Manifiestos `.nmod` |
| `boot/` | Limine y su configuración |
| `tools/image-builder/` | Genera las ISO y empaqueta módulos |
| `scripts/` | Compilar, ejecutar y probar |
| `docs/` | [Arquitectura](docs/architecture.md) e informes de desarrollo |

## Tamaños medidos

Compilación `release`:

| Elemento | Bytes |
|---|---:|
| Kernel x86-64 | 422 168 |
| Kernel i686 | 379 528 |
| Módulo del escritorio | 19 104 |
| `NanoOS-Modern.iso` | 9 574 400 |
| `NanoOS-Installer.iso` | 26 351 616 |

En memoria, el escritorio ocupa 40 KiB del módulo más 16 KiB de pila de su
tarea; quitarlo los libera.

## Hoja de ruta

Lo que sigue son **planes**, no funciones existentes. El orden pone el
almacenamiento y la firma antes de la red: sin ellos no se puede instalar "solo
lo necesario" desde fuera de la imagen.

1. **Paquetes.** Instalarlos desde dentro del sistema, actualizarlos y aislar
   su código.
2. **Recuperación automática.** Volver sola a la versión anterior si la nueva
   no llega a arrancar.
3. **Más hardware.** AHCI y virtio para disco y red.
4. **Red y perfil `server`.** IPv4, UDP, TCP y un servidor HTTP fuera del
   kernel; TLS después.
5. **Perfil `ai`.** Inferencia de un modelo pequeño en modo usuario, dentro de un
   presupuesto de memoria medido.
6. **Otras plataformas.** AArch64 y RISC-V; un perfil reducido o terminal remoto
   para ESP32.

Trabajo pendiente en lo que ya existe:

- **Almacenamiento:** un sistema de archivos persistente y diario o copia en
  escritura.
- **Procesos:** señales, control de trabajos, sockets y `fork` con copia en
  escritura.
- **Módulos:** separar los controladores del kernel, con comunicación y
  aislamiento definidos.
- **Interfaz:** ventanas superpuestas y arrastrables y widgets.
- **Plataforma:** pruebas en hardware real y con Secure Boot.

## Limitaciones

- Solo probado en QEMU (emulación TCG); sin hardware real, USB ni Secure Boot.
- Los módulos van firmados, pero **el kernel y el cargador no se verifican**:
  quien pueda reescribir la partición de arranque puede sustituirlos.
- La clave de firma es de desarrollo, sin rotación ni revocación.
- El módulo del escritorio corre en anillo 0, sin aislamiento.
- No hay red.
- El almacenamiento usa un único disco ATA; el almacén tiene 8 huecos de hasta
  160 KiB.
- `tmpfs` vive en memoria (archivos de hasta 64 KiB); solo perdura lo que se
  guarda en el almacén.
- Límites fijos: 8 tareas, 8 descriptores por tarea y 2 MiB de espacio de
  usuario.
- Las llamadas al sistema todavía no tienen número de versión.

## Licencia

[MIT](LICENSE). Los binarios de Limine en `boot/limine/` mantienen su propia
licencia (BSD de 2 cláusulas).
