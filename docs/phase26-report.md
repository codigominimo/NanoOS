# Nano OS: informe de la fase 26

## Objetivo

Instalar Nano OS en un disco, arrancarlo sin el medio de instalación y
conservar la selección de módulos entre reinicios.

## Qué se implementó

- ISO `NanoOS-Installer.iso` (BIOS y UEFI): el kernel moderno recibe como módulo
  de Limine la imagen de la partición de arranque.
- Orden `install disk erase`: invalida el MBR anterior, copia la partición,
  prepara la de datos, **relee y compara** lo escrito y graba el MBR al final.
  Una instalación interrumpida no se reconoce como instalada.
- Disco instalado (`nano_module::layout`): MBR con una ESP FAT16 de 8 MiB
  (sector 2048) y una partición de datos tipo `0x7F` (sector 18432) con el
  almacén de instantáneas y un sector `NANOCFG1` con la selección.
- En un disco instalado, `module install` y `module remove` guardan la
  selección; al arrancar sustituye a `nano.macros`.
- El almacén detecta la partición de datos. En un disco sin instalar sigue
  usando el disco desde el sector 0, como antes.
- `run-qemu.ps1` admite `-Installer` y `-NoCdrom`.
- Corregido el número de sectores de la entrada UEFI de El Torito, que declaraba
  una cuarta parte del tamaño de la imagen.
- Versión 0.26.0.

## Reproducir

```powershell
powershell -ExecutionPolicy Bypass -File scripts/test.ps1
```

Instalación manual en un disco virtual vacío de 16 MiB:

```powershell
$f = [IO.File]::Create("$PWD\dist\disk.img"); $f.SetLength(16MB); $f.Close()
```

```powershell
powershell -ExecutionPolicy Bypass -File scripts/run-qemu.ps1 -Edition modern -Installer -DiskPath dist/disk.img -Commands "install disk erase,exit"
```

```powershell
powershell -ExecutionPolicy Bypass -File scripts/run-qemu.ps1 -Edition modern -Firmware uefi -NoCdrom -DiskPath dist/disk.img
```

## Resultados de aceptación y regresión

Ejecutados el 2026-12-25 con QEMU (TCG) en Windows.

- 20 de 20 casos QEMU (15 anteriores y 5 nuevos) y la comprobación de
  reparación del superbloque. La autoprueba sigue en 27 de 27, también sobre un
  disco instalado.
- Pruebas en el host: 23.

| Caso nuevo | Comprueba |
| --- | --- |
| Instalador BIOS | Uso sin `erase`, instalación y guardado de la selección |
| Disco instalado, UEFI sin CD | Selección conservada, almacén en la partición, autoprueba, rechazo de `install` sin medio |
| Segundo arranque del disco | `desktop` y el almacén persisten |
| Instalador UEFI | Instalación en disco vacío |
| Disco pequeño | Instalación rechazada |

## Mediciones

Fase 25 y fase 26 medidas en el mismo equipo, 5 arranques por configuración,
alternando ambas.

| Métrica | Fase 25 | Fase 26 | Diferencia |
| --- | --- | --- | --- |
| ISO Legacy | 1.118.208 B | 1.122.304 B | +4.096 B |
| ISO Modern | 9.541.632 B | 9.545.728 B | +4.096 B |
| Kernel i686 | 375.432 B | 379.528 B | +4.096 B |
| Kernel x86-64 | 409.912 B | 414.056 B | +4.144 B |
| Hasta el prompt, Legacy BIOS (mediana) | 1.674 ms | 1.659 ms | dentro del ruido |
| Hasta el prompt, Modern BIOS (mediana) | 2.688 ms | 2.458 ms | dentro del ruido |
| Hasta el prompt, Modern UEFI (mediana) | 5.745 ms | 5.697 ms | dentro del ruido |
| Heap en reposo, Legacy / Modern | 32 / 48 KiB | 32 / 48 KiB | 0 |
| Marcos usados en reposo, Legacy / Modern | 64 / 67 | 64 / 67 | 0 |

Las diferencias de tiempo son menores que la variación entre ejecuciones.

Medidas propias de la instalación (una ejecución cada una):

- `NanoOS-Installer.iso`: 26.322.944 B.
- El instalador retiene 8 MiB de RAM para la imagen; la ISO normal no.
- `install disk erase` añade unos 8,4 s a un arranque del instalador.
- Arranque del disco instalado hasta el prompt (UEFI): 6.537 ms.

## Límites

- El disco instalado **arranca solo por UEFI**. Para BIOS falta escribir el
  cargador de Limine en el MBR.
- Solo el disco ATA primario maestro, por PIO. Sin AHCI no sirve en la mayoría
  de equipos actuales.
- `install disk erase` borra el disco entero; no convive con otros sistemas.
- Se instala la edición moderna; no hay instalador para i686.
- No hay actualización, paquetes, firmas ni recuperación.
- La selección guarda qué módulos se eligen; el código sigue todo en el kernel.
- Solo se ha probado en QEMU.

## Siguiente fase

Paquetes locales firmados y cargador de módulos (fase 27 en
[architecture.md](architecture.md)).
