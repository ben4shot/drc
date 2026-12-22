#!/bin/bash
# Prueba de encender el GamePad desde el PC. Con `drcd --solo-mando` abierto y el mando conectado:
#   sudo bash archivo/probar_encendido.sh
# Lee la clave WoWL, duerme el mando en reposo con escucha (raw 4 1 05), cierra la sesión y emite la trama 20 s.
set -u
[ "$(id -u)" = 0 ] || { echo "Hace falta root: sudo bash $0"; exit 1; }
cd "$(dirname "$0")/.." || exit 1
[ -p /tmp/drc_ctl ] || { echo "Abre antes la sesión (drcd --solo-mando) y enciende el mando."; exit 1; }
python3 archivo/leer_clave_wowl.py --guardar-conf --esperar 20 || exit 1
echo "[*] Durmiendo el mando: su luz debe apagarse."
echo 'raw 4 1 05' > /tmp/drc_ctl
sleep 3
echo "[*] Cerrando la sesión de drcd (hasta 20 s)..."
pkill -INT -x drcd
for _ in $(seq 1 100); do pgrep -x drcd >/dev/null || break; sleep 0.2; done
pgrep -x drcd >/dev/null && { echo "drcd no se ha cerrado: ciérralo con Ctrl+C y ejecuta: sudo python3 archivo/reenvio_encendido.py --clave --segundos 20"; exit 1; }
sleep 2
echo "[*] Emitiendo la trama 20 s. Mira si el mando se enciende solo."
echo | python3 archivo/reenvio_encendido.py --clave --segundos 20
