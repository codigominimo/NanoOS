# Nano OS: arquitectura y hoja de ruta

## Estructura del repositorio

| Ruta | Contenido | Portable |
| --- | --- | --- |
| `kernel/module/` | `nano-module`: manifiestos, recorrido PCI abstracto, registro de módulos. `no_std`, sin dependencias ni `unsafe`, con pruebas en el host | Sí |
| `kernel/core/` | `nano-core`: memoria, interrupciones, tareas, procesos, archivos, controladores, ganchos y cargador de módulos | No (x86) |
| `kernel/desktop/` | `nano-desktop`: gestor de ventanas, módulo cargable | No (x86-64) |
| `kernel/legacy/`, `kernel/modern/` | Entrada i686 (Multiboot2) y x86-64 (protocolo Limine) | No |
| `kernel/user/` | Programas de anillo 3 | No |
| `modules/` | Manifiestos `.nmod` incluidos en la imagen | Sí |
| `tools/image-builder/` | Genera las ISO (ISO 9660, El Torito, FAT16) | Host |
| `boot/` | Limine y su configuración | No |
| `scripts/` | Compilar, ejecutar en QEMU y probar | Host |

## Arranque

Firmware → Limine → kernel → memoria e interrupciones → recorrido PCI →
selección de módulos → tareas `idle` y `shell` → activación de módulos →
consola serie (COM1).

Los macromódulos del perfil se eligen en la línea de órdenes del kernel:
`nano.macros=desktop` en `boot/modern/limine.conf`.

## Contratos versionados

| Contrato | Versión | Dónde |
| --- | --- | --- |
| Manifiesto de módulo | `nmod 1` | `kernel/module/src/manifest.rs` |
| ABI de módulos cargables | 1 (tablas `repr(C)`) | `kernel/module/src/abi.rs` |
| Archivo de módulo | `NKO2`, firmado con Ed25519 | `kernel/module/src/image.rs` |
| Paquete local | `NPK1`, firmado; solo módulos `tool.*` | `kernel/module/src/package.rs` |
| Disco instalado | MBR + dos ESP (ranuras A y B) + datos; selección `NANOCFG1`; módulo en el sector 2600 de datos | `kernel/module/src/layout.rs` |
| Capacidades | `interfaz@versión` (`block@1`, `input@1`) | manifiestos |
| Módulos | `nombre>=x.y.z`, compatible dentro de la misma versión mayor | manifiestos |
| Llamadas al sistema | números 1 a 54, por `int 0x80`; **sin número de versión todavía** | `kernel/core/src/user.rs` |
| IPC | solo tuberías anónimas; sin protocolo de mensajes | `kernel/core/src/user.rs` |

Entre el kernel y un módulo cargable solo cruzan estructuras `repr(C)` y dos
tablas de funciones versionadas. El resto del código se enlaza en una sola
imagen.

## Modelo de módulos

- **Instalado**: lo pide una raíz (base, hardware, core, perfil o usuario) o es
  dependencia de una. El conjunto se recalcula desde las raíces, así que un
  componente compartido existe una vez y sobrevive mientras alguien lo necesite.
- **Activo**: instalado y con su código en marcha.
- **Cargado**: solo `desktop.windows` tiene su código fuera de la imagen; se
  carga al activarlo y se libera al quitarlo. Los demás módulos van enlazados
  en el kernel.

Tipos: `base`, `driver`, `core`, `service`, `macro`. Activación: `boot` o
`demand`. Descarga: `safe` o `never`. Solo se declara `safe` cuando hay una
parada comprobada (ATA por sondeo sin IRQ, almacén, tarea gráfica).

## Decisiones

| Decisión | Motivo | Coste |
| --- | --- | --- |
| Manifiestos de texto analizados bajo demanda | Sin asignaciones ni estructuras fijas por módulo | Se vuelve a analizar en cada consulta; la resolución es cuadrática, aceptable con decenas de módulos y a revisar con cientos |
| Crate `nano-module` separado | Permite probar la resolución en el host; `nano-core` solo compila para el metal | Un crate más |
| Registro sin contadores de referencias | El cierre de dependencias desde las raíces no puede desincronizarse | Recalcular al cambiar |
| Parada cooperativa de la tarea gráfica | Evita matar una tarea que tenga el cerrojo de dibujo | Hasta un tick de espera |
| `desktop` como primer macromódulo | Es el único con capacidades reales; `server` exige una pila de red que no existe | — |
| Módulos cargables en anillo 0 | El dibujo comparte memoria y cerrojo con la consola | Sin aislamiento: un fallo del módulo detiene el sistema |
| Formato plano `NKO2` | El kernel no interpreta ELF | Hace falta empaquetar en el anfitrión |
| Controladores aún en el kernel | Solo el escritorio se ha separado | Quitarlos no ahorra RAM de código |

## Hoja de ruta

Las fases 1 a 24 (arranque, memoria, procesos, archivos, persistencia, tuberías,
poll/epoll/select) tienen su informe en `docs/`.

| Fase | Objetivo | Criterio de aceptación |
| --- | --- | --- |
| 25 (hecha) | Detección PCI, manifiestos, resolución, macromódulo `desktop` | `scripts/test.ps1` |
| 26 (hecha, solo UEFI) | Instalador mínimo: particiones, copiar Base+Core a disco, persistir la selección de módulos | Arrancar desde disco sin la ISO y conservar la selección |
| 27 (hecha, solo x86-64) | Cargador de módulos con ABI versionada; escritorio fuera del kernel | El módulo se carga desde ISO y disco; uno dañado se rechaza |
| 28 (hecha) | Módulos firmados con Ed25519 | Un módulo alterado o sin firma válida se rechaza |
| 29 (hecha) | Paquetes locales firmados | Un módulo ausente de la imagen se instala y se ejecuta; alterado se rechaza |
| 30 (hecha) | Actualización A/B de un disco instalado y vuelta atrás manual | Actualizar conserva los datos y se puede volver al sistema anterior |
| Después | Actualización atómica y recuperación | Cortar la actualización y arrancar la versión anterior |
| 29 | AHCI y virtio (bloque y red) | Persistencia en q35 sin IDE |
| 30 | Red (IPv4, UDP, TCP) y macromódulo `server` con HTTP fuera del kernel | Petición HTTP desde el host; TLS en una fase posterior |
| 31 | Macromódulo `ai`: GGUF, tokenizador y un modelo diminuto en anillo 3 | Inferencia dentro de un presupuesto de memoria medido |
| Más tarde | Puertos AArch64 y RISC-V; perfil reducido o terminal remoto para ESP32 | Por definir |

El orden pone el almacenamiento y la firma de paquetes antes de la red: sin
ellos no se puede instalar "solo lo necesario" desde fuera de la imagen.
