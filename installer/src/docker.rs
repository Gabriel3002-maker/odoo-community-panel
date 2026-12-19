//! Docker itself: noticing that it is missing and installing it with Docker's official script, so
//! a bare server needs nothing done beforehand.

use crate::{output, random, say, show};
use std::{fs, path::Path, thread::sleep, time::Duration};

const SCRIPT_URL: &str = "https://get.docker.com";

/// Docker answers and has Compose v2.
pub fn ready() -> bool {
    output("docker", &["info"], None).is_ok() && output("docker", &["compose", "version"], None).is_ok()
}

fn has(program: &str) -> bool {
    output(program, &["--version"], None).is_ok()
}

/// Whether the installer can put Docker on this machine by itself; the reason when it cannot.
pub fn installable() -> Result<(), String> {
    if !cfg!(target_os = "linux") || !Path::new("/etc/os-release").exists() {
        return Err("solo se instala solo en Linux (Debian, Ubuntu, Fedora, CentOS...)".into());
    }
    if !has("curl") && !has("wget") {
        return Err("hace falta curl o wget para descargar el instalador de Docker".into());
    }
    Ok(())
}

/// Downloads Docker's script to a file of its own, so it can be looked at, and runs it.
pub fn install() -> Result<(), String> {
    installable()?;
    let script = std::env::temp_dir().join(format!("get-docker-{}.sh", random(12)?));
    let path = script.display().to_string();
    let download = if has("curl") {
        output("curl", &["-fsSL", "--max-time", "120", "-o", &path, SCRIPT_URL], None)
    } else {
        output("wget", &["-q", "-T", "120", "-O", &path, SCRIPT_URL], None)
    };
    let result = download.and_then(|_| {
        let text = fs::read_to_string(&script).map_err(|e| format!("no se pudo leer lo descargado: {e}"))?;
        if !text.starts_with("#!") {
            return Err(format!("{SCRIPT_URL} no devolvio un script"));
        }
        say(&format!(
            "  descargado {SCRIPT_URL}; se ejecuta (paquetes oficiales de Docker)"
        ));
        show("env", &["DEBIAN_FRONTEND=noninteractive", "sh", &path])
    });
    fs::remove_file(&script).ok();
    result?;

    // The packages normally start the service; make sure it also starts at every boot.
    output("systemctl", &["enable", "--now", "docker"], None)
        .or_else(|_| output("service", &["docker", "start"], None))
        .map_err(|e| format!("Docker se instalo pero no arranca: {e}"))?;
    for _ in 0..30 {
        if ready() {
            say("  Docker instalado y funcionando");
            return Ok(());
        }
        sleep(Duration::from_secs(1));
    }
    Err("Docker se instalo pero no responde; revisa: systemctl status docker".into())
}
