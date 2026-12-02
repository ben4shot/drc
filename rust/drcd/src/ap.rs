use std::collections::HashMap;
use std::fs;
use std::net::Ipv4Addr;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use crate::dhcp::run_dhcp_server;

#[derive(Debug, Clone)]
pub struct ApConfig {
    pub iface: String,
    pub regdom: String,
    pub channel: u32,
    pub base_mac: String,
    pub psk: String,
    pub mtu: u32,
    pub server_ip: Ipv4Addr,
    pub client_ip: Ipv4Addr,
    pub hostapd_bin: String,
}

impl ApConfig {
    pub fn from_conf_map(m: &HashMap<String, String>) -> Self {
        let hostapd_bin = [
            "/root/drc/build_local/prefix/bin/hostapd",
            "build_local/prefix/bin/hostapd",
            "hostapd",
        ]
        .iter()
        .find(|p| **p == "hostapd" || Path::new(p).exists())
        .unwrap_or(&"hostapd")
        .to_string();

        Self {
            iface: m
                .get("WIFI_IFACE")
                .cloned()
                .unwrap_or_else(|| "wlp1s0".into()),
            regdom: m
                .get("WIFI_REGDOM")
                .cloned()
                .unwrap_or_else(|| "CL".into()),
            channel: m
                .get("WIFI_CHANNEL")
                .and_then(|v| v.parse().ok())
                .unwrap_or(161),
            base_mac: m
                .get("WIFI_BASE_MAC")
                .cloned()
                .unwrap_or_else(|| "d8:3a:dd:56:c5:00".into()),
            psk: m.get("WIFI_WPA_PSK").cloned().unwrap_or_else(|| {
                "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff".into()
            }),
            mtu: m
                .get("DRC_MTU")
                .and_then(|v| v.parse().ok())
                .unwrap_or(1756),
            server_ip: Ipv4Addr::new(192, 168, 1, 10),
            client_ip: Ipv4Addr::new(192, 168, 1, 11),
            hostapd_bin,
        }
    }
}

/// Genera el contenido de `hostapd.conf` compatible con Wii U GamePad (WMM + WPA2-CCMP).
pub fn render_hostapd_conf(cfg: &ApConfig) -> String {
    let mac_hex: String = cfg
        .base_mac
        .chars()
        .filter(|c| c.is_ascii_hexdigit())
        .collect::<String>()
        .to_ascii_lowercase();
    format!(
        "# Generado por drcd\n\
         ssid=WiiU{mac_hex}\n\
         wpa_psk={psk}\n\
         interface={iface}\n\
         driver=nl80211\n\
         logger_stdout=-1\n\
         logger_stdout_level=2\n\
         ctrl_interface=/var/run/hostapd\n\
         ctrl_interface_group=wheel\n\
         hw_mode=a\n\
         channel={ch}\n\
         beacon_int=100\n\
         dtim_period=3\n\
         macaddr_acl=0\n\
         auth_algs=3\n\
         wmm_enabled=1\n\
         uapsd_advertisement_enabled=1\n\
         wmm_ac_be_acm=0\n\
         wmm_ac_be_aifs=2\n\
         wmm_ac_be_cwmin=4\n\
         wmm_ac_be_cwmax=5\n\
         wmm_ac_be_txop_limit=47\n\
         wmm_ac_bk_acm=0\n\
         wmm_ac_bk_aifs=7\n\
         wmm_ac_bk_cwmin=4\n\
         wmm_ac_bk_cwmax=10\n\
         wmm_ac_bk_txop_limit=0\n\
         wmm_ac_vi_acm=0\n\
         wmm_ac_vi_aifs=3\n\
         wmm_ac_vi_cwmin=4\n\
         wmm_ac_vi_cwmax=5\n\
         wmm_ac_vi_txop_limit=94\n\
         wmm_ac_vo_acm=0\n\
         wmm_ac_vo_aifs=3\n\
         wmm_ac_vo_cwmin=4\n\
         wmm_ac_vo_cwmax=5\n\
         wmm_ac_vo_txop_limit=47\n\
         ieee80211n=1\n\
         ignore_broadcast_ssid=2\n\
         wpa=2\n\
         wpa_key_mgmt=WPA-PSK\n\
         wpa_pairwise=CCMP\n",
        psk = cfg.psk,
        iface = cfg.iface,
        ch = cfg.channel
    )
}

fn run_quiet(prog: &str, args: &[&str]) {
    let _ = Command::new(prog)
        .args(args)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

pub struct ApGuard {
    iface: String,
    hostapd: Child,
    dhcp_running: Arc<AtomicBool>,
    pub client_ready: Arc<AtomicBool>,
    dhcp_thread: Option<thread::JoinHandle<()>>,
}

impl ApGuard {
    pub fn start(cfg: &ApConfig) -> Result<Self, String> {
        let _ = fs::create_dir_all("/tmp/drc_conf");
        let conf_path = "/tmp/drc_conf/generated_ap_normal.conf";
        fs::write(conf_path, render_hostapd_conf(cfg))
            .map_err(|e| format!("No se pudo escribir {conf_path}: {e}"))?;

        run_quiet("iw", &["reg", "set", &cfg.regdom]);
        run_quiet("ip", &["link", "set", &cfg.iface, "down"]);
        run_quiet("ip", &["link", "set", &cfg.iface, "address", &cfg.base_mac]);
        run_quiet("ip", &["addr", "flush", "dev", &cfg.iface]);
        run_quiet(
            "ip",
            &[
                "addr",
                "add",
                &format!("{}/24", cfg.server_ip),
                "dev",
                &cfg.iface,
            ],
        );
        run_quiet(
            "ip",
            &["link", "set", &cfg.iface, "mtu", &cfg.mtu.to_string(), "up"],
        );
        run_quiet("iw", &["dev", &cfg.iface, "set", "power_save", "off"]);

        eprintln!(
            "[drcd/ap] Lanzando {} en {} (canal {}, MTU {})",
            cfg.hostapd_bin, cfg.iface, cfg.channel, cfg.mtu
        );
        let hostapd = Command::new(&cfg.hostapd_bin)
            .arg(conf_path)
            .stdin(Stdio::null())
            .spawn()
            .map_err(|e| format!("No se pudo lanzar {}: {e}", cfg.hostapd_bin))?;

        let dhcp_running = Arc::new(AtomicBool::new(true));
        let client_ready = Arc::new(AtomicBool::new(false));
        let dr = Arc::clone(&dhcp_running);
        let cr = Arc::clone(&client_ready);
        let iface_c = cfg.iface.clone();
        let srv = cfg.server_ip;
        let cli = cfg.client_ip;
        let dhcp_thread = thread::Builder::new()
            .name("drcd-dhcp".into())
            .spawn(move || {
                if let Err(e) = run_dhcp_server(&iface_c, srv, cli, dr, cr) {
                    eprintln!("[drcd/dhcp] Error: {e}");
                }
            })
            .map_err(|e| e.to_string())?;

        Ok(Self {
            iface: cfg.iface.clone(),
            hostapd,
            dhcp_running,
            client_ready,
            dhcp_thread: Some(dhcp_thread),
        })
    }

    /// Espera hasta que el GamePad reciba IP por DHCP (o aparezca asociado en `iw`).
    pub fn wait_for_gamepad(&self, running: &AtomicBool) -> bool {
        eprintln!("[drcd/ap] Esperando conexión del GamePad en {}...", self.iface);
        while running.load(Ordering::Relaxed) {
            if self.client_ready.load(Ordering::SeqCst) {
                return true;
            }
            if let Ok(out) = Command::new("iw")
                .args(["dev", &self.iface, "station", "dump"])
                .output()
            {
                if String::from_utf8_lossy(&out.stdout).contains("Station ") {
                    // Dar un instante al intercambio DHCP
                    thread::sleep(Duration::from_millis(500));
                    return true;
                }
            }
            thread::sleep(Duration::from_millis(300));
        }
        false
    }
}

impl Drop for ApGuard {
    fn drop(&mut self) {
        self.dhcp_running.store(false, Ordering::SeqCst);
        if let Some(t) = self.dhcp_thread.take() {
            let _ = t.join();
        }
        let _ = self.hostapd.kill();
        let _ = self.hostapd.wait();
        run_quiet("ip", &["addr", "flush", "dev", &self.iface]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_wiiu_hostapd_conf() {
        let mut m = HashMap::new();
        m.insert("WIFI_IFACE".into(), "wlp1s0".into());
        m.insert("WIFI_CHANNEL".into(), "161".into());
        m.insert("WIFI_BASE_MAC".into(), "d8:3a:dd:56:c5:00".into());
        let cfg = ApConfig::from_conf_map(&m);
        let conf = render_hostapd_conf(&cfg);
        assert!(conf.contains("ssid=WiiUd83add56c500\n"));
        assert!(conf.contains("channel=161\n"));
        assert!(conf.contains("interface=wlp1s0\n"));
        assert!(conf.contains("wpa_pairwise=CCMP\n"));
    }
}
