# Nano OS: informe de la fase 29

## Objetivo

Instalar y ejecutar un módulo que no viene en ninguna imagen, desde un paquete
local firmado.

## Qué se implementó

- Paquete `.npk` (`nano_module::package`): manifiesto y módulo `NKO2`, con una
  firma Ed25519 sobre el conjunto. Solo se admiten nombres `tool.*`.
- ABI de herramienta: una función que recibe texto y devuelve texto, sin
  servicios del kernel.
- Cuatro huecos de 32 KiB en la partición de datos del disco instalado.
- Al arrancar, los manifiestos verificados se añaden al catálogo. El código se
  lee y se vuelve a verificar al activar el módulo, y se libera al quitarlo.
- Orden `run NOMBRE TEXTO`.
- `nano-image-builder make-package` y `add-package`.
- Ejemplo `tool.crc32` en `dist/packages/`.
- Versión 0.29.0. Solo x86-64.

## Usar

Con un disco ya instalado:

```powershell
target\release\nano-image-builder.exe add-package disco.img dist\packages\tool.crc32.npk
```

```text
nano> module install tool.crc32
nano> run tool.crc32 123456789
```

## Pruebas

26 casos QEMU y la reparación del superbloque (27 `PASS`), más las pruebas en
host. Nuevo: instalar y ejecutar el paquete, conservarlo tras reiniciar,
quitarlo y rechazarlo con un byte alterado.

## Mediciones

| Tamaño | Fase 28 | Fase 29 |
|---|---:|---:|
| Kernel x86-64 (ELF) | 413 720 B | 422 168 B |
| Kernel i686 (ELF) | 379 528 B | 379 528 B |
| `tool.crc32.npk` | — | 4 847 B |
| `NanoOS-Modern.iso` | 9 566 208 B | 9 574 400 B |
| `NanoOS-Installer.iso` | 26 343 424 B | 26 351 616 B |

## Límites

- El paquete lo copia el anfitrión; no hay descarga ni instalación desde dentro
  del sistema.
- El módulo se ejecuta en anillo 0: la ABI no le ofrece servicios, pero nada le
  impide acceder a la memoria. La firma es la única barrera.
- `run` acepta una sola palabra y 256 B de salida.
- Sin dependencias entre paquetes probadas, actualización de versiones ni orden
  para borrar el archivo del disco.
- Un disco instalado con una fase anterior no tiene huecos; hay que
  reinstalarlo.
