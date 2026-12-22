# Energía, batería, estado y LEDs

## Batería: `(5,0x00)` [mando]

Devuelve 6 B (los pide al STM8 con su orden 10). `get battery`. El informe de entrada trae además un byte de carga y
los bits de energía (`0x01` corriente, `0x02` botón de encendido, `0x40` cargando, `0x80` USB): ver
[entrada.md](entrada.md).

## Estado del mando [mando]

- `(4,0x05)`: devuelve el estado (1 B). `get state`.
- `(4,0x04)`: información del sistema (28 B). `get sysinfo`.
- `(4,0x01)`, 1 B: cambiar de estado: `0x05` = apagar dejando la escucha WoWL (ver [wowl.md](wowl.md)), `0x06` =
  apagar del todo, `0x02` = modo actualización de firmware (**no usar**); valores fuera de 0/2/5/6/10/12 → error `0x0e`. **Fuera de la lista blanca de `drc`**.
- `(4,0x1a)`: parámetro de arranque; con ciertos flags apaga el mando. Fuera de la lista blanca.

## LED de mensaje: `(5,0x02)`, 102 B [firmware]

Formato: `u16, u16, {u8, u8, u8}[32], u16`: una secuencia de 32 pasos. El mando la pasa tal cual al STM8 (orden 12),
que la guarda y la reproduce con el PWM. Sin probar.

## LEDs (PWM del STM8) [firmware]

El STM8 maneja **4 canales PWM** (TIM1/TIM2, ~244 Hz). Modos: apagado, fijo y parpadeo (~4 Hz al 50 %). Nivel de 0
a 200 (= 0–100 %). La orden directa para fijar un canal existe en el ARM pero **nada la llama**: los LEDs solo se
mueven con el patrón del LED de mensaje y con los estados internos. Ver [stm8.md](stm8.md).

## Apagado automático sin vídeo [firmware + mando]

Conectado pero sin recibir vídeo, el mando se apaga solo a los **~75 s, aunque se usen los botones** (medido el 2026-12-21:
75 s dos veces). En LVC es la máquina `WIIACTIVE`: «waiting streaming» (0x700a6) arma una alarma de 10 s; al vencer pasa a
otro estado de espera («connection failed» / «waiting restreaming») con una alarma de 60 s
(`ALM_APLMAIN_WIIACTIVE_AUTO_POWER_OFF`). El modo de apagado del LCD no interviene. `drcd --solo-mando` lo evita con una
imagen negra fija (confirmado en el mando el 2026-12-21, con el LCD apagado en modo 0).

## Apagado al perder la red

Al cortar la consola, el mando manda 7 DELBA, reintenta ADDBA cada ~1 s y probes durante unos 10 s, y se calla
**[consola]**. Con `drc`, el servicio `drc-ausencia` cierra la sesión si el mando falta más de 30 s.
