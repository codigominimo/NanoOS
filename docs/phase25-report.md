# Nano OS: informe de la fase 25

## Objetivo

Detectar el hardware, seleccionar módulos según lo detectado, resolver
dependencias y demostrar un primer macromódulo.

El trabajo se desarrolló sobre la fase 20 y después se integró sobre la fase 24.

## Qué se implementó

- Crate portable `nano-module`: manifiesto `nmod 1`, recorrido PCI (incluidos
  puentes) y registro con dependencias, capacidades, versiones, conflictos,
  componentes compartidos y reversión si un arranque falla.
- Siete módulos en `modules/`: `base.platform`, `base.video`, `drv.ps2-input`,
  `drv.ata-pio`, `core.store`, `desktop.windows` y el macromódulo `desktop`.
- El registro gobierna el ATA, el almacén persistente y la tarea gráfica:
  parados, no tocan los puertos ni reservan pila.
- Órdenes `hw`, `modules` y `module info|install|remove|start|stop`.
- Dispositivos sin controlador listados como `unsupported`, con aviso de
  recuperación si es de almacenamiento.
- Versión 0.25.0.

## Reproducir

```powershell
powershell -ExecutionPolicy Bypass -File scripts/test.ps1
```

```powershell
powershell -ExecutionPolicy Bypass -File scripts/run-qemu.ps1 -Edition modern
```

## Resultados de aceptación y regresión

Ejecutados el 2026-12-25 con QEMU (TCG) en Windows.

- Línea base: fase 24 sin cambios, 12 de 12 casos QEMU y la comprobación de
  reparación del superbloque.
- Fase 25: 15 de 15 casos QEMU (los 12 anteriores y 3 nuevos) y la comprobación
  del superbloque. La autoprueba sigue en 27 de 27.
- Pruebas en el host: 21 (`nano-module` y `nano-image-builder`).

| Caso nuevo | Comprueba |
| --- | --- |
| Modern BIOS | Detección, quitar y reinstalar `desktop`, rechazo de paradas y eliminaciones inseguras, autoprueba después |
| Legacy BIOS | `desktop` rechazado en i686 |
| Modern UEFI sin IDE | Almacenamiento no instalado, AHCI sin soporte, aviso de recuperación |

## Mediciones

Fase 24 y fase 25 medidas en el mismo equipo, 5 arranques por configuración,
alternando ambas.

| Métrica | Fase 24 | Fase 25 | Diferencia |
| --- | --- | --- | --- |
| ISO Legacy | 1.093.632 B | 1.118.208 B | +24.576 B |
| ISO Modern | 9.506.816 B | 9.541.632 B | +34.816 B |
| Kernel i686 | 350.480 B | 375.432 B | +24.952 B |
| Kernel x86-64 | 376.704 B | 409.912 B | +33.208 B |
| Hasta el prompt, Legacy BIOS (mediana) | 1.641 ms | 1.651 ms | +10 ms |
| Hasta el prompt, Modern BIOS (mediana) | 2.395 ms | 2.533 ms | +138 ms |
| Hasta el prompt, Modern UEFI (mediana) | 5.657 ms | 5.680 ms | +23 ms |
| Heap en reposo, Legacy / Modern | 32 / 48 KiB | 32 / 48 KiB | 0 |
| Marcos usados en reposo, Legacy / Modern | 64 / 67 | 64 / 67 | 0 |
| Marcos gestionables, Legacy / Modern BIOS | 15.929 / 64.881 | 15.923 / 64.863 | −6 / −18 |

El tiempo va desde que se lanza QEMU hasta que el host ve el prompt: incluye
firmware y gestor de arranque y varía entre ejecuciones. No se ha separado qué
parte del aumento se debe al recorrido PCI, al tamaño del kernel o al texto
adicional por el puerto serie.

### Coste incremental de `desktop`

Quitar `desktop` baja el heap usado de 48 a 32 KiB: es la pila de la tarea
gráfica. El código y los búferes estáticos del escritorio **siguen en la
imagen**. `core.store` y `drv.ata-pio` no cambian el heap al pararse.

## Límites

- Instalar y quitar solo afecta al registro en memoria: no se guarda al
  reiniciar, no se copia nada a disco y no se carga código.
- No hay instalador, paquetes, firmas, actualización ni recuperación de
  arranque; "recuperación" es hoy un aviso y la consola serie.
- `base.*` y `drv.ps2-input` los inicializa siempre el arranque; el registro
  solo los describe y los marca como no descargables.
- El ATA usa los puertos heredados del canal primario; la detección PCI decide
  si se activa, pero no lee sus BAR.
- PCI solo por los puertos `0xCF8`/`0xCFC`, sin ECAM ni ACPI.
- No se ha probado en hardware real.
- `server`, `ai` y `embedded` no existen todavía.
- Las llamadas al sistema siguen sin versión.

## Siguiente fase

Instalador mínimo en disco con la selección de módulos persistente (fase 26 en
[architecture.md](architecture.md)).
