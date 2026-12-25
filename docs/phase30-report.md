# Nano OS: informe de la fase 30

## Objetivo

Actualizar un disco instalado sin borrar sus datos y poder volver al sistema
anterior.

## Qué se implementó

- Dos ranuras de sistema (A y B), cada una con su partición de arranque de 8 MiB
  y su área de módulo. El almacén, la selección y los paquetes son comunes.
- `install disk update` (desde el medio de instalación): retira del MBR la
  ranura que va a sobrescribir, la escribe, la relee y por último escribe el MBR
  que la activa.
- `install rollback`: reactiva la otra ranura. `install status`: estado.
- Un sistema en marcha usa el módulo de la ranura desde la que arrancó.
- Un disco de fases anteriores se actualiza conservando los datos, sin ofrecer
  vuelta atrás: ese sistema no reconocería la tabla nueva.
- El disco mínimo pasa a 40 960 sectores (20 MiB).
- Versión 0.30.0.

## Pruebas

31 casos QEMU y la reparación del superbloque (32 `PASS`), más las pruebas en
host. Nuevo: actualizar, arrancar la ranura nueva con la instantánea intacta,
volver atrás y arrancar la anterior. La línea de órdenes del kernel se marca en
una ranura para comprobar cuál arrancó el firmware.

## Límites

- La vuelta atrás es **manual**. Si el sistema nuevo no arranca, no hay recuento
  de intentos: hay que arrancar el instalador y ejecutar `install rollback`.
- No se ha probado cortar la corriente durante una actualización; la garantía
  viene del orden de escritura.
- Actualizar desde un disco de una fase anterior no se ha probado en QEMU.
- Que el firmware arranque la primera partición del MBR se ha comprobado con
  OVMF, no en hardware real.
- El instalador no compara versiones: permite instalar un sistema más antiguo.
