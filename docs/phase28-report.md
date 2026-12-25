# Nano OS: informe de la fase 28

## Objetivo

Que el kernel ejecute solo módulos firmados. Los paquetes quedan fuera de esta
fase.

## Qué se implementó

- `nano_module::sha512` y `nano_module::ed25519` (RFC 8032, portado de
  TweetNaCl, de dominio público), sin dependencias ni `unsafe`.
- Formato `NKO2`: el anterior más 64 bytes de firma sobre cabecera, imagen y
  reubicaciones. La suma FNV-1a se mantiene para distinguir un archivo dañado de
  uno falsificado.
- El cargador verifica la firma sobre el mismo búfer que después carga.
- `build.ps1` genera una vez `keys/module-dev.seed` (ignorado por git) e
  incrusta la clave pública en el kernel. Sin clave (`cargo check`) se incrusta
  una clave nula que no acepta ningún módulo.
- Versión 0.28.0.

## Reproducir

```powershell
powershell -ExecutionPolicy Bypass -File scripts/test.ps1
```

## Pruebas

22 casos QEMU y la reparación del superbloque (23 `PASS`), más las pruebas en
host: vectores de la RFC 8032 (pruebas 1 y 2) y de SHA-512, rechazo de firmas
alteradas, de otra clave y no canónicas. En QEMU, un módulo modificado con la
suma recalculada se rechaza con `module signature is not valid`.

## Mediciones

| Tamaño | Fase 27 | Fase 28 |
|---|---:|---:|
| Kernel x86-64 (ELF) | 405 528 B | 413 720 B |
| Kernel i686 (ELF) | 379 528 B | 379 528 B |
| Módulo del escritorio | 19 040 B | 19 104 B |
| `NanoOS-Modern.iso` | 9 558 016 B | 9 566 208 B |
| `NanoOS-Installer.iso` | 26 335 232 B | 26 343 424 B |

El tiempo que añade la verificación a la carga no se ha medido.

## Límites

- La firma protege el archivo del módulo. El kernel y el cargador no se
  verifican y no hay Secure Boot: quien pueda reescribir la partición de
  arranque puede sustituir el kernel.
- La clave es de desarrollo, sin cifrar en disco; no hay rotación ni
  revocación.
- La firma no lleva versión mínima: un módulo antiguo firmado con la misma clave
  y ABI se acepta.
- El código de firma del anfitrión no está protegido contra canales laterales.
- Un disco instalado con otra clave o con la fase 27 arranca en consola hasta
  reinstalarlo.
