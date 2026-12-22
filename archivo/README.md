# Archivo: herramientas de investigación

Con ellas se averiguó cómo funciona el GamePad (encendido por WoWL, vinculación, lápiz, tiempos). **No hacen falta para
usarlo**: de eso se encargan `drcd` y `drc-app`. No se mantienen.

| Qué | Archivos |
|---|---|
| Captura de la consola y del mando | `captura_vinculo.py`, `captura_encendido.py`, `wowl_captura.py` |
| Trama de encendido | `drc_wowl.py`, `drc_wowl_nl.py`, `leer_clave_wowl.py`, `reenvio_encendido.py`, `probar_encendido.sh` |
| Vídeo, audio y pantalla | `rafagas.py`, `kick_test.py`, `gray_steps.py`, `av_sync_clip.sh`, `audio_probe.py`, `pad_lcd_probe.py`, `diag_pc.sh` |
| Lápiz | `pen_pressure.py` (calibración de la presión) |
| systemd de la Raspberry Pi | `drc-wake-al-parar.conf`, `zz-hora.conf` |

Algunas usaban los scripts anteriores en Python y bash (`start_drc.sh`, `drc_ap.py`, `drc_wake.py`, `padtest.py`...), que
se retiraron el 2026-12-22, y ya no funcionan enteras: `diag_pc.sh`, `pen_pressure.py` y la captura en vivo de
`wowl_captura.py`. Aquellos scripts siguen en el historial: `git show 6ccb0c7:drchost/start_drc.sh`.
