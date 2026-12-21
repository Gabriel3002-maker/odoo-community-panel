//! Keeps the environments away from the server itself: they run whatever code their developers
//! write. Only the web ports stay open to them, because Odoo asks for its own pages through them.

use crate::plan::SSH_PORT;
use crate::say;
use std::process::Command;

/// Where the panel puts the project networks (see the backend's `docker/networks.rs`).
const PROJECTS: &str = "10.201.0.0/16";

/// The rules, in the order they have to be matched.
fn rules() -> [Vec<&'static str>; 2] {
    [
        vec!["allow", "from", PROJECTS, "to", "any", "port", "80,443", "proto", "tcp"],
        vec!["deny", "from", PROJECTS],
    ]
}

fn ufw(args: &[&str]) -> Option<String> {
    let out = Command::new("ufw").env("LC_ALL", "C").args(args).output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

fn active() -> bool {
    ufw(&["status"]).is_some_and(|s| s.contains("Status: active"))
}

pub fn protect_host() {
    if !active() {
        say(&format!(
            "  aviso: ufw no esta activo; los entornos pueden llegar a otros puertos de este servidor (SSH).\n  \
             Activalo y vuelve a actualizar, o bloquea en tu cortafuegos lo que venga de {PROJECTS} salvo 80 y 443"
        ));
        return;
    }
    // Above what is already there, so no earlier rule lets them through: the last inserted ends
    // first. With no rules yet there is no position 1, and appending in order does the same.
    let inserted = rules().iter().rev().all(|rule| {
        let mut args = vec!["insert", "1"];
        args.extend(rule);
        ufw(&args).is_some()
    });
    if inserted || rules().iter().all(|rule| ufw(rule).is_some()) {
        say("  cortafuegos: desde los entornos solo se llega al servidor por 80 y 443");
    } else {
        say(&format!(
            "  aviso: no se pudieron poner las reglas de ufw para {PROJECTS}"
        ));
    }
    // The door into the containers; the panel itself only lets in the addresses each environment lists.
    let door = ssh_door_rule();
    if ufw(&door.iter().map(String::as_str).collect::<Vec<_>>()).is_some() {
        say(&format!(
            "  cortafuegos: puerto {SSH_PORT} abierto (acceso SSH a los contenedores)"
        ));
    } else {
        say(&format!("  aviso: no se pudo abrir el puerto {SSH_PORT} en ufw"));
    }
}

fn ssh_door_rule() -> Vec<String> {
    [
        "allow",
        &format!("{SSH_PORT}/tcp"),
        "comment",
        "odoo-panel: SSH a los contenedores",
    ]
    .map(String::from)
    .to_vec()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_web_ports_are_allowed_before_everything_else_is_denied() {
        let [allow, deny] = rules();
        assert_eq!(allow[0], "allow");
        assert!(allow.contains(&"80,443") && allow.contains(&PROJECTS));
        assert_eq!(deny, ["deny", "from", "10.201.0.0/16"]);
    }

    #[test]
    fn the_ssh_door_rule_matches_the_published_port() {
        assert_eq!(ssh_door_rule()[1], format!("{SSH_PORT}/tcp"));
    }
}
