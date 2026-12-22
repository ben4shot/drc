# Llevar drc a otro sistema

## 1. Lo que necesita el equipo
- Un adaptador Wi-Fi 5 GHz que pueda ser AP **y exponga el TSF** (`/sys/class/net/<if>/tsf`). El rtw89 del kernel no lo
  expone: hay parche en `drc-wifi-drivers`. En la Raspberry Pi 4 se usa el chip interno con brcmfmac parcheado.
- PipeWire; `cage`/`labwc`/`Hyprland` según la
  sesión del mando; `nasm` para compilar x264 con ensamblador (sin él, imagen a tirones).

## 2. Describe tu hardware, no toques el código
1. Con un adaptador conocido no hace falta: `DRC_PLATFORM="auto"` (el del ejemplo) elige el perfil por el driver
   (rtw89 → `usb-rtw89`, brcmfmac → `rpi4-internal`). Para otro, copia `config/platforms/generic.conf` a
   `config/platforms/<mi-equipo>.conf` y ajusta `DRC_MTU`, `VSTRM_PAYLOAD_SIZE` (= MTU − 62), `TS_OFFSET_US`.
2. En `config/drc.conf`: `WIFI_IFACE`, `WIFI_CHANNEL`, `DESKTOP_SESSION`, `GAMEPAD_AUTOSTART`, `DRC_*` y, si hiciste un
   perfil propio, `DRC_PLATFORM="<mi-equipo>"`.
   Lo que escribas en `drc.conf` pisa al perfil. Se puede forzar por entorno (`DRC_PLATFORM`, `DRC_HOSTAPD_BIN`...).
3. Si algo del sistema no se puede expresar así (gestor de red, firewall, audio), hay ganchos en `drc.conf`:
   `FIREWALL_OPEN`, `DRC_CHANNEL_PENALTY_CMD`, `DRC_ESCRITORIO_DISPLAY`, `DRC_ESCRITORIO_PREPARAR`.

## 3. Compilar
- Todo en este equipo (x264 parcheado, libdrc, hostapd/wpa_supplicant, `drcd` y `drc-app`): `bash drchost/build_local.sh`
  → `build_local/prefix` (sin root; también por partes: `--x264 --libdrc --hostap --rust`).
- Compilar en otro equipo por ssh (p. ej. una Raspberry Pi ARM): `drchost/build_userspace.sh` con
  `DRC_BUILD_HOST=usuario@host`.
- hostapd lleva `CONFIG_TENDONIN` (`drchost/patch_hostap_drc.py` ajusta el defconfig); indica otro binario con
  `HOSTAPD_BIN` en `drc.conf` si no está en `build_local/prefix/bin`.

## 4. Verificar
`sudo drcd --solo-mando` (solo botones), `sudo drcd --escritorio` (con imagen) y, con la sesión abierta, `drc-app probador`.
`pytest` sin variables corre las pruebas que no necesitan hardware.

## Qué es de tu setup y qué es del proyecto
Del proyecto: protocolo, `libdrc`, parches, `drcd` y `drc-app`. Del setup: todo lo que está en `drc.conf` y en tu perfil de
plataforma. `drcd` no se ha probado en la Raspberry Pi: lo que había para ella (servicios y scripts en Python y bash) está en
el historial de git, en `6ccb0c7`.
