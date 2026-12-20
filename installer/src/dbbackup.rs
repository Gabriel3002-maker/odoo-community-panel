//! A daily copy of the panel's own database (users, projects, environments) and of its keys.

use crate::{say, write_private};
use std::{fs, path::Path, process::Command};

const CRON: &str = "/etc/cron.d/odoo-panel-backup";
/// Copies kept.
const KEEP: usize = 14;

fn script(dir: &Path) -> String {
    format!(
        r#"#!/bin/sh
# Creado por odoo-panel-install: copia diaria de la base del panel.
set -eu
umask 077
cd '{dir}'
mkdir -p db-backups
f="db-backups/panel-$(date +%Y%m%d-%H%M%S).dump"
docker compose --env-file .env -f docker-compose.yml exec -T db pg_dump -U panel -Fc panel </dev/null >"$f.tmp"
test -s "$f.tmp"
mv "$f.tmp" "$f"
# Sin las claves la copia no se puede usar.
cp .env db-backups/env.copy
ls -1t db-backups/panel-*.dump | tail -n +{oldest} | xargs -r rm -f
"#,
        dir = dir.display(),
        oldest = KEEP + 1,
    )
}

fn cron(dir: &Path) -> String {
    let dir = dir.display();
    format!("40 2 * * * root sh '{dir}/backup-db.sh' >>'{dir}/backup-db.log' 2>&1\n")
}

/// Writes the script, makes a first copy now and schedules the daily one. A failure here is only a
/// warning: the panel is already installed.
pub fn schedule(dir: &Path) {
    let done = || -> Result<(), String> {
        let dir = fs::canonicalize(dir).map_err(|e| e.to_string())?;
        if dir.display().to_string().contains(['\'', '%', '\n']) {
            return Err("la carpeta tiene caracteres que cron no admite".into());
        }
        let file = dir.join("backup-db.sh");
        write_private(&file, &script(&dir))?;
        let status = Command::new("sh").arg(&file).status().map_err(|e| e.to_string())?;
        if !status.success() {
            return Err("la primera copia fallo".into());
        }
        if !Path::new("/etc/cron.d").is_dir() {
            return Err(format!("no hay /etc/cron.d; programa tu: sh {}", file.display()));
        }
        fs::write(CRON, cron(&dir)).map_err(|e| format!("no se pudo escribir {CRON}: {e}"))
    };
    match done() {
        Ok(()) => say(&format!(
            "  copia diaria de la base del panel en {}/db-backups (se guardan {KEEP})",
            dir.display()
        )),
        Err(e) => say(&format!("  aviso: sin copia automatica de la base del panel: {e}")),
    }
}

pub fn unschedule() {
    fs::remove_file(CRON).ok();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_copy_runs_daily_and_keeps_a_few() {
        let dir = Path::new("/opt/odoo-panel");
        let s = script(dir);
        assert!(s.contains("cd '/opt/odoo-panel'") && s.contains("tail -n +15"));
        assert!(cron(dir).starts_with("40 2 * * * root sh '/opt/odoo-panel/backup-db.sh'"));
        // cron treats % as a line break.
        assert!(!cron(dir).contains('%'));
    }
}
