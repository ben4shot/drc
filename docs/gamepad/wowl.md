# Encendido remoto (Wake-on-WLAN)

Funciona en los dos sentidos con la consola: el mando enciende la Wii U (Inicio rápido) y la Wii U enciende el
mando. Con `drc` también: `drcd --esperar` arranca con el POWER del mando y `drcd` enciende el mando dormido. Las dos
confirmadas en el mando.

## Cómo se arma la trama de encendido (2026-12-21) [consola]

Las dos tramas de `encendido-20261213-123354.pcap` se descifran, con el MIC válido, con la clave WoWL de la EEPROM que
leyó `wiiu_probe` el 2 de noviembre (la de la pareja con la consola). El cuerpo de 25 B es:

| bytes | contenido |
|---|---|
| 0 | `00` |
| 1–6 | MAC de la consola (lo que compara el filtro del mando) |
| **7** | **estado: `01` = encender normal, `02` = segundo plano** (`CCRCDCWakeState`, el último byte de `WowlWakeDrc`) |
| 8–24 | basura que cambia en cada encendido (memoria sin limpiar) |

El cifrado es CCMP estándar: con esa clave y ese cuerpo `trama_wake()` reproduce la de la consola byte a byte. Nuestras
tramas anteriores llevaban `00` en el byte 7, y con ellas el mando daba ACK sin encenderse.
Confirmado en el mando el 2026-12-21: se encendió con una trama generada con la clave de su vinculación con el PC.

`drcd --solo-mando` lo hace solo (`rust/drcd/src/wowl.rs`): al conectarse el mando guarda su clave en
`/var/lib/drc/wowl.conf`; al salir lo deja en reposo con `(4,0x01) 05` y anota el canal en `mando_dormido`; al arrancar,
si existe esa marca, emite la trama en modo monitor hasta que el mando la confirma y después levanta el AP. Solo en modo
dedicado (sin Wi-Fi simultáneo en el mismo adaptador). Ciclo completo confirmado en el mando el 2026-12-21.
Con rtw89 cada subida de la interfaz cuesta 2,6 s: por eso `drcd` la deja bajada y la sube hostapd.

Dormido solo escucha en el canal de su **última sesión**, que pudo ser con otro equipo (el PC y el POCO comparten la red):
si no contesta en el anotado, `drcd` lo llama en los demás (`DRC_CHANNELS`) **[mando]** (2026-12-22, desde el POCO F3).
Escucha en el canal donde se **asoció**: si después sigue un cambio anunciado en las balizas (CSA, `CHAN_SWITCH` de
hostapd), el mando no se desconecta, pero dormido sigue escuchando en el de antes **[mando]** (2026-12-22). Por eso
`DRC_CANAL_DORMIR` lo muda, lo desasocia para que vuelva a entrar ahí (~1 s) y entonces lo duerme; cerrar tarda ~3,5 s. Con
rtw89 el CSA va bien; ath11k (QCA6390) no lo termina solo, porque el firmware no manda el evento de cuenta: hace falta que
el driver lo acabe por plazo. Con POWER no da tiempo y se duerme donde esté.
El orden se cambia con `DRC_CANALES_ENCENDER`. En modo monitor cada cambio de canal cuesta ~2,5 s (rtw89) y no se aplica si
el adaptador ya cree estar en él: entonces hay que pasar antes por otro, y sin configurar se aprovecha para llamar ahí.
El recuento de tramas confirmadas de ath11k no sirve para saber si lo ha oído: da 22 de 30 también en un canal equivocado.

El «MIC no estándar» del aviso del mando que se cita más abajo era un error de muestra: las 3 primeras copias de cada
ráfaga salen en HT (MCS 0) y llevan un MIC que no cuadra; las demás (1902 de 1908, a 6 Mb/s) son CCMP estándar. Se
probaba siempre con la primera. No hace falta volcar la ROM del chip.

## El mando avisa al encenderse [consola + mando]

Al pulsar POWER, el mando emite una **ráfaga** (cientos de copias en 50–200 ms) de una trama de datos QoS **ToDS,
protegida (CCMP), de 71 B**:

- dirección 1 = dirección 3 = MAC de la consola (o del equipo con `drc`), dirección 2 = MAC del mando;
- QoS `07 00` (TID 7);
- cabecera CCMP con **PN = 1**;
- 29 B cifrados + MIC.

La consola en reposo emite su primer beacon ~1,2 s después y el mando se asocia ~0,5 s más tarde. A veces el mando
solo manda probes por todos los canales, sin la ráfaga.

`drc-wake` arranca la sesión al ver esa ráfaga **o** un probe del mando vinculado, sin descifrar nada.

`drcd --esperar` (`rust/drcd/src/espera.rs`) hace lo mismo sin Python, fijo en el canal de la última sesión
(`/var/lib/drc/ultimo_canal`): ahí sale la ráfaga, y los probes pasan por todos. Confirmado en el mando
el 2026-12-22.

Captura en el PC: `sudo python3 archivo/wowl_captura.py` (con la sesión parada).

## La consola enciende el mando [firmware]

El mando apagado mantiene la radio escuchando con un **filtro de paquetes** (no con el WoWL estándar de Broadcom,
que este firmware no trae): id `0x80`, máscara `ff×6`, patrón de 6 B en el **offset 15 de la trama ya pasada a
Ethernet** (plantilla en `LVC.bin` 0xb0af4) = la MAC WoWL guardada. Con 14 B de cabecera Ethernet, el offset 15 es el
**byte 1 del cuerpo 802.11**. Cuerpo de **25 B**: `00` + MAC + 18 B en cero. La trama se descifra con la **clave WoWL** (16 B, AES-CCM).

- El mando da su clave con `(1,0x08)` (16 B), y está también en el bloque de configuración que devuelve `(5,0x06)`:
  clave en `0x6d`, MAC en `0x7f`, cada una seguida de su CRC16 (inicial `0xffff`, polinomio reflejado `0x8408`).
- La consola la configura con `SetWowlSettings` (comando de la consola 107, 31 B: clave + byte + MAC) y despierta
  con `WowlWakeDrc` (209, 7 B: MAC + 1 B).

## Cómo la enciende la consola, visto en el aire (2026-12-13) [consola + mando]

Captura: `~/drc_capturas/encendido-20261213-123354.pcap` (`archivo/captura_encendido.py`, TP-Link en monitor, canal 48).
Consola `40:d2:8a:00:00:01`, mando `aa:bb:cc:dd:ee:01`. Se vieron dos encendidos.

- La consola manda una **ráfaga** de QoS data **FromDS**, protegida, de **67 B**: FC `88 42`, duración `0x003c`,
  A1 = mando, A2 = A3 = consola, QoS `07 00`, **PN = 1** (cabecera CCMP `01 00 00 20 00 00 00 00`), 25 B cifrados +
  MIC 8. Va a 6 Mb/s. Es el formato del aviso del mando, pero en sentido contrario.
- Cada trama sale 1 + 15 veces (reintentos: el mando dormido no confirma). Luego la consola manda otra con la
  secuencia +1 y el **mismo cuerpo**. Así sigue **hasta que el mando confirma con un ACK**, y ahí termina la ráfaga:
  17 secuencias (263 tramas, 63 ms) en un encendido, 8 (116 tramas, 27 ms) en el otro. Se supone que el mando escucha
  a ratos (ciclo de reposo).
- ~1,7 s después del ACK, el mando hace probe («WiiU40d28a000001»), autenticación abierta, asociación, ADDBA y el 4-way,
  y arranca el vídeo.
- **El PN vale 1 en las dos ráfagas**: misma clave y mismo nonce, así que el XOR de los dos textos cifrados es el XOR
  de los textos en claro. Los bytes 0–7 del cuerpo son iguales en los dos encendidos. **Cambian los bytes 8–9, 12–13
  y 20–21**, así que el cuerpo de la consola no es «`00` + MAC + 18 ceros». El mando, además, no protege contra
  repeticiones (acepta PN 1 otra vez).
- La clave WoWL antigua (`wowl_get_1_8.bin`, de cuando el mando estaba vinculado con la Pi) no descifra estas tramas.
  Es de esperar, porque el mando se volvió a vincular con la consola.
- Otros datos: con el mando conectado, la consola manda una trama nula en claro cada ~3,42 s. Al apagarse, el mando
  envía disassoc con motivo 8, y la consola deja de emitir beacons en ~1 s (también cuando se apaga solo el mando).
- Diferencia con la prueba del POCO F3: allí el mando **confirmaba** casi todas las tramas y no se encendía. Aquí no
  confirma ninguna hasta la última. Esto apunta a que en aquella prueba el mando no estaba en el reposo WoWL. Ese
  apagado se hizo con el botón; aquí el mando lo apagó la consola.

## RESUELTO: encender el mando desde el PC reenviando la trama (2026-12-13) [consola + mando]

`archivo/reenvio_encendido.py` **enciende el mando desde el PC (TP-Link, rtw89)** reenviando EN EL AIRE la trama de 67 B
capturada de la consola (`encendido-*.pcap`), tal cual, repitiéndola con la secuencia subiendo como hace la consola.

Esto cierra lo que quedaba abierto:
- El TP-Link/rtw89 **sí inyecta en monitor** (el script lo comprueba primero oyéndose a sí mismo). El POCO F3
  (ath11k) no tiene monitor, por eso allí no se podía.
- El mando se enciende con la trama **reenviada literal**: no hace falta descifrarla ni regenerarla, y **no comprueba
  anti-repetición** (acepta PN=1 otra vez). La hipótesis del «MIC no estándar» era un callejón sin salida: el MIC de la
  trama real vale tal como está.
- Basta con tener UNA captura de encendido de esa pareja consola↔mando. Para que `drc` lo genere por sí mismo (sin
  captura previa) aún haría falta la clave WoWL de la vinculación actual; pero para encenderlo, el reenvío basta.

Superado el 2026-12-21: `drcd` genera la trama con la clave de la vinculación, sin captura previa (arriba). Sin medir:
cuánto tiempo sigue respondiendo el mando en reposo.

## Historial de la investigación (hasta el 2026-12-13) [mando]

Se conserva por los datos del firmware. Las hipótesis sobre el MIC quedaron descartadas y el fallo era el byte 7 del
cuerpo (ver «Cómo se arma la trama de encendido»).

**2026-12-07:** el aviso del propio mando (ráfaga ToDS de `~/drc_capturas/wowl_mando.pcap`) **sí se descifra** con la
clave de `(1,0x08)` y el nonce estándar de CCMP (prioridad 7, A2 = mando, PN = 1). Cuerpo: `00 d8:3a:dd:56:c5:00` + 18
ceros. El intento de la Pi fallaba porque ponía la MAC en el byte 15 del cuerpo, no en el 1 (ya corregido en
`archivo/drc_wowl.py`). `descifrar()` no lo veía porque el **MIC no cuadra** con la AAD estándar. Se probó sin éxito:
- los 65 536 valores de FC;
- la cabecera cruda;
- con y sin QoS, SC y duración;
- banderas de B0;
- PN 0, 1 y 2;
- MIC en claro;
- largos de 4 a 16.

`descifrar_ctr()` lee el cuerpo sin comprobar el MIC.

La trama corregida se probó el 2026-12-13 (ACK sin encenderse) y, ya con el byte de estado, encendió el mando el
2026-12-21.

### Lo que dice el firmware de radio (`WIFI.bin`, 2026-12-07)
- `wowl_pkt` es el iovar 0x9c (acción «set» 0x139, `WIFI.c` de Ghidra, sin nombre de función). Exige largo `0x19` y
  offset `0x0f`, y arma una trama Ethernet 802.3 de 39 B. Los 14 primeros bytes son la cabecera: destino, origen y
  largo = 25. Los 25 restantes son los datos, todos en cero salvo la MAC en el offset 15 (byte 1 de los datos). La
  envía `FUN_00009ac8`, que pone la cabecera 802.11 a mano: FC `0x4188` (ToDS, protegida), A1 = A3 = destino, A2 =
  origen, QoS `07 00`, prioridad 7. La cabecera CCMP la escribe una rutina de la ROM (`0x814a54`), que no está en
  `WIFI.bin`; la clave es la de `+0x3810` del `wlc`.
- LVC instala la clave con `wsec_key`: índice 0, 16 B, algoritmo 4 (AES-CCM), flags `0x80`, `ea` = MAC de la
  consola. Antes fija `wsec` = 4 y `wpa_auth` = 0x80 (WPA2-PSK).
- Ojo con `WIFI_IOVARS.md`: los registros reales son `{nombre, varid u16, flags u16, tipo u16, minlen u16}`. El escaneo
  quedó desplazado un registro: el id de cada nombre es el que figura en la fila siguiente.
- El MIC del aviso sigue sin cuadrar con nada probado. Además de lo de arriba: direcciones intercambiadas o en cero,
  largo de B0 de 0 a 79, prefijos SNAP o Ethernet en el mensaje, y la cabecera cruda como AAD.
- Prueba desde el POCO F3 (`archivo/drc_wowl_nl.py`, 2026-12-07): con el mando apagado, el AP en el canal 36 emite 51 B por
  trama (QoS 26 + cuerpo 25, sin SNAP). El mando confirma la mayoría (42 de 50), pero **no se enciende**.

### Captura en el aire de la prueba desde el POCO F3 (2026-12-07)
Con el TP-Link en monitor en el canal 36: la trama sale como se esperaba (FromDS, QoS 7, PN=1, 25 B, MIC CCMP
estándar válido) y el mando responde con ACK y CTS, pero no se enciende. Dos hipótesis abiertas:
- el MIC no estándar del mando;
- el modo de apagado: la escucha WoWL solo se activa con el byte `0xbbf2c` == 3 de LVC; probar `ShutdownPad` desde
  el equipo en vez del botón.

### Qué deja al mando escuchando (firmware LVC, 2026-12-13)
- `0xbbf2c` es el **estado pedido** a la máquina de estados `mc_state`: `FUN_0003080c(estado)` avisa a `aplmain`
  (callback de `FUN_00030ada`, `0x60af4`), que lo guarda ahí. Lo llama `(4,0x01)` `CCRCDCSysSetDrcState` (y `(4,0x0e)`)
  con el byte del payload.
- Al apagar, `aplmain` (`0x6108e`) mira ese byte: si es **3** llama a `FUN_00020316`, que instala la clave y la MAC
  WoWL (`wsec_key`) y el filtro de paquetes (`pkt_filter_add/enable/mode`); con cualquier otro valor no lo arma.
- Tabla de transiciones (`0xb1678`): desde el estado 0 (activo) se puede ir a 1, 3, 4, 5, 6 y 12; 3 y 4 no tienen
  salida (apagados). libdrc documenta 0 = normal, 2 = **modo actualización (no usar)**, 4 y 6 = apagar; el 3 no lo
  documenta y es el apagado con escucha WoWL.
- El manejador de `(4,0x01)` (`0x36566`) traduce el payload antes de pedir el estado: 0→0, 2→6, **5→3**, 6→4, 10→1,
  12→12; cualquier otro valor responde error `0x0e` (probado con `03`).
- Por eso `ShutdownPad()` de libdrc (`4 1 06`, estado 4) apaga sin escucha: 0 ACK en las pruebas del 2026-12-13
  (canales 36–48). Lo que hay que mandar es `raw 4 1 05` (el «SLEEP» que devuelve `get state`).

### Trama generada con la clave de la vinculación con el PC (2026-12-13)
- Con `raw 4 1 05` el mando queda escuchando en el **canal de la sesión** (40) y confirma (ACK) la trama generada
  (`archivo/reenvio_encendido.py --clave`), pero **no se enciende**. Tampoco con PN alto (`--pn 0x10000000000`): no es el
  contador de repetición.
- Cabecera idéntica a la de la consola: `88 42`, duración `0x3c`, QoS `07 00`, CCMP PN = 1, KeyID 0, 67 B.
- El cuerpo de la consola **no es fijo**: en una misma ráfaga (misma clave y PN) hay dos contenidos cifrados que
  difieren en los bytes 8–9, 12–13 y 20–21 del cuerpo (XOR `2be7`, `a14d`, `f870`). Los bytes 0–7 no cambian
  (`00` + MAC + 1 byte). Nuestra trama lleva ceros ahí.
- La captura del aviso del mando (`wowl_mando.pcap`) trae **FCS** (4 B, CRC válido): el cuerpo cifrado es de 25 B, no
  29. Con el largo correcto el MIC sigue sin cuadrar: probadas las 65 536 FC × SC × QoS × 12 nonces, y el mensaje como
  trama Ethernet, con SNAP o con ceros añadidos.
- Antes de dormir, LVC también activa el iovar `isobit` (`FUN_0001c184`), que no está en `WIFI.bin`: debe de estar en
  la ROM del chip, igual que la rutina CCMP de `0x814a54`. Sin la ROM no se puede ver cómo verifica la trama.

### Volcar la ROM del chip de radio (descartado: ya no hace falta)
- LVC trae el controlador DHD de Broadcom con sus iovars de bus: `membytes` (leer y escribir memoria del chip por
  SDIO), `memsize`, `dump`, `vars`, `download`, `devreset`, `sleep`… Las cadenas están en `0xba282`–`0xba34d`, y la
  tabla de iovars las cita en `0xb36e4` (`dump`) y `0xb3bf0` (`membytes`).
- Con `membytes` se podría leer la ROM del chip (la rutina CCMP de `0x814a54` y el iovar `isobit`). Falta ver si
  alguna orden que llega de fuera (UVC/HID o los `raw` de drc) llega hasta esos iovars, o si solo los usa el propio LVC.
  `devreset`, `download` y la escritura de `membytes` pueden dejar la radio inservible hasta reiniciar: no usarlos.
