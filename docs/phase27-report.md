# Nano OS: informe de la fase 27

## Objetivo

Sacar el escritorio de la imagen del kernel, cargarlo desde un archivo con una
ABI versionada y medir la RAM que se ahorra sin él. La firma de módulos queda
para una fase posterior.

## Qué se implementó

- `nano_module::abi`: dos tablas `repr(C)` versionadas (`KernelApi` y
  `ModuleApi`, `ABI_VERSION = 1`). El kernel llama al módulo siempre con el
  cerrojo de dibujo tomado; el módulo no tiene cerrojos ni imprime por su
  cuenta.
- Formato `.nko` (`nano_module::image`): cabecera de 32 bytes, imagen y lista de
  reubicaciones, con suma FNV-1a. `nano-image-builder pack-module` lo genera a
  partir del ELF; el kernel no interpreta ELF.
- `kernel/desktop`: gestor de ventanas, puntero, editor de teclas y paneles,
  compilado como código independiente de la posición (19 040 bytes).
- `kernel/core/src/desktop.rs`: cargador. Código de solo lectura, datos no
  ejecutables, descarga al quitar el módulo.
- `framebuffer.rs` queda en primitivas y consola a pantalla completa.
- Origen del archivo: módulo de Limine al arrancar desde ISO; en un disco
  instalado, 512 sectores de la partición de datos (desde el sector 2600).
- Versión 0.27.0. Solo x86-64.

## Reproducir

```powershell
powershell -ExecutionPolicy Bypass -File scripts/test.ps1
```

## Pruebas

21 casos QEMU y la reparación del superbloque (22 `PASS`), más las pruebas en host. Nuevo en
esta fase: quitar y volver a cargar el módulo, cargarlo desde el disco
instalado, y rechazar un módulo con un byte alterado dejando la consola
utilizable.

## Mediciones

QEMU, Modern, BIOS, 256 MiB. La fase 26 se compiló desde `a28785a`.

| Frames de 4 KiB en uso tras arrancar | Fase 26 | Fase 27 |
|---|---:|---:|
| Con escritorio | 67 | 80 |
| Tras `module remove desktop` | 67 | 70 |

| Tamaño | Fase 26 | Fase 27 |
|---|---:|---:|
| Kernel x86-64 (ELF) | 414 056 B | 405 528 B |
| Región de Limine del kernel | 744 KiB | 716 KiB |
| Kernel i686 (ELF) | 379 528 B | 379 528 B |
| `NanoOS-Modern.iso` | 9 545 728 B | 9 558 016 B |
| `NanoOS-Installer.iso` | 26 322 944 B | 26 335 232 B |

Lectura de las cifras:

- Quitar el escritorio libera 40 KiB del módulo (10 frames) y los 16 KiB de heap
  de la tarea gráfica, como ya hacía la fase 26 con esta última.
- Quedan 12 KiB de tablas de páginas (3 frames) que no se liberan al descargar.
- Frente a la fase 26, en disco instalado y **sin** escritorio el ahorro neto es
  de 16 KiB (28 KiB menos de kernel, 12 KiB más de tablas).
- Desde la ISO, Limine reserva además 20 KiB con la copia del archivo, así que
  sin escritorio se usan 4 KiB **más** que antes.
- **Con** escritorio se usan 24 KiB más que antes en disco instalado: el módulo
  ocupa páginas enteras y lleva su propio código de soporte.

El ahorro es pequeño porque el escritorio era pequeño. Lo que aporta la fase es
el mecanismo: código que no está en la imagen del kernel y se carga solo si se
selecciona.

## Límites

- La suma de comprobación detecta daños, **no autentica**: quien pueda escribir
  el disco o el medio puede ejecutar código en el kernel. Falta la firma.
- El módulo se ejecuta en anillo 0 sin aislamiento. Un fallo suyo detiene el
  sistema.
- Hay un solo hueco de módulo y una sola ABI; no hay carga genérica por nombre,
  paquetes ni actualización.
- Un disco instalado con la fase 26 no tiene el archivo: arranca en consola con
  un aviso hasta reinstalarlo.
