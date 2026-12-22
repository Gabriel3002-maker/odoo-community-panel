//! Backup and restore of an environment's databases and filestore.

use super::{db_name, odoo_name, Orchestrator};
use std::time::Duration;
use uuid::Uuid;

const VOLUME: &str = "odoo-panel-backups";

// Modules of the source or target repos that the target's code cannot load in its Odoo version.
const BLOCKED_PY: &str = r#"
import ast, os
def modules(root):
    found = {}
    for path, dirs, files in os.walk(root):
        dirs[:] = [d for d in dirs if not d.startswith('.') and d != 'node_modules']
        if '__manifest__.py' in files:
            try:
                with open(os.path.join(path, '__manifest__.py'), encoding='utf-8') as f:
                    found[os.path.basename(path)] = ast.literal_eval(f.read())
            except Exception:
                found[os.path.basename(path)] = {'installable': False}
            dirs[:] = []
    return found
series = os.environ['SERIES']
target = modules('/target')
for name in sorted(set(modules('/source')) | set(target)):
    m = target.get(name)
    version = str((m or {}).get('version', ''))
    if m is None or not m.get('installable', True) or (len(version.split('.')) > 3 and not version.startswith(series + '.')):
        print('BLOCKED ' + name)
"#;

const WAIT_PG: &str = r#"set -e
set -o pipefail
n=0
until pg_isready -h "$HOST" -U odoo >/dev/null 2>&1; do
  n=$((n + 1))
  if [ "$n" -ge 30 ]; then echo "DB_UNAVAILABLE: la base de datos no responde"; exit 5; fi
  sleep 2
done
sql() { psql -h "$HOST" -U odoo -d postgres -v ON_ERROR_STOP=1 -At -c "$1"; }
LIST="select datname from pg_database where not datistemplate and datname <> 'postgres' and datname not like 'zz_predeploy_%' order by 1"
"#;

// Exit codes: 6 there is no database to back up.
const BACKUP: &str = r#"DBS=$(sql "$LIST")
if [ -z "$DBS" ]; then echo "NO_DATABASES: el entorno todavia no tiene ninguna base de datos"; exit 6; fi
trap 'rc=$?; [ "$rc" = 0 ] || rm -rf "$DIR"; exit $rc' EXIT
mkdir -p "$DIR"
for db in $DBS; do
  case "$db" in *[!A-Za-z0-9_.-]*) echo "nombre de base no soportado: $db"; exit 7;; esac
  echo "respaldando la base $db..."
  pg_dump -h "$HOST" -U odoo -Fc -f "$DIR/$db.dump" "$db"
  if [ -d "/data/filestore/$db" ]; then tar -czf "$DIR/$db.files.tar.gz" -C "/data/filestore/$db" .; fi
done
echo "SIZE_KB $(du -sk "$DIR" | cut -f1)""#;

// Everything is restored under temporary names first; the current data is only replaced once
// all of it loaded correctly.
const RESTORE: &str = r#"ls "$DIR"/*.dump >/dev/null 2>&1 || { echo "este respaldo no tiene archivos"; exit 6; }
: > /tmp/list
cleanup() {
  rc=$?
  while read -r db tmp; do
    sql "DROP DATABASE IF EXISTS \"$tmp\" WITH (FORCE)" >/dev/null 2>&1 || true
    rm -rf "/data/filestore/$tmp"
  done < /tmp/list
  exit $rc
}
trap cleanup EXIT
mkdir -p /data/filestore
printf '%s\n' "$BLOCKED" | grep . > /tmp/blocked || true
i=0
for f in "$DIR"/*.dump; do
  db=$(basename "$f" .dump)
  i=$((i + 1))
  tmp="zz_predeploy_restore_$i"
  echo "$db $tmp" >> /tmp/list
  echo "cargando la base $db..."
  sql "DROP DATABASE IF EXISTS \"$tmp\" WITH (FORCE)" >/dev/null
  sql "CREATE DATABASE \"$tmp\"" >/dev/null
  pg_restore -h "$HOST" -U odoo -d "$tmp" --no-owner --exit-on-error "$f"
  # Before anything is replaced: the target's code must be able to load what the backup has installed.
  psql -h "$HOST" -U odoo -d "$tmp" -v ON_ERROR_STOP=1 -Atc "select name from ir_module_module where state in ('installed','to upgrade') order by 1" > /tmp/have
  # This image's grep treats an empty pattern file as "match everything".
  missing=""
  # grep finding nothing is the good case; with set -e and pipefail it would end the script.
  if [ -s /tmp/blocked ]; then missing=$(grep -Fx -f /tmp/blocked /tmp/have | paste -sd' ' - || true); fi
  if [ -n "$missing" ]; then echo "INCOMPATIBLE $missing"; exit 8; fi
  rm -rf "/data/filestore/$tmp"
  mkdir "/data/filestore/$tmp"
  if [ -f "$DIR/$db.files.tar.gz" ]; then tar -xzf "$DIR/$db.files.tar.gz" -C "/data/filestore/$tmp"; fi
done
echo "reemplazando los datos actuales..."
for old in $(sql "$LIST"); do
  sql "DROP DATABASE \"$old\" WITH (FORCE)" >/dev/null
  rm -rf "/data/filestore/$old"
done
while read -r db tmp; do
  sql "ALTER DATABASE \"$tmp\" RENAME TO \"$db\"" >/dev/null
  rm -rf "/data/filestore/$db"
  mv "/data/filestore/$tmp" "/data/filestore/$db"
done < /tmp/list
chown -R "$(stat -c %u:%g /data)" /data/filestore
echo "RESTORE_OK $(cut -d' ' -f1 /tmp/list | tr '\n' ' ')""#;

impl Orchestrator {
    async fn backup_helper(
        &self,
        name: &str,
        db_password: &str,
        dir: String,
        script: &str,
        extra: Vec<String>,
        mounts: Vec<String>,
    ) -> Result<(i64, String), bollard::errors::Error> {
        let short = Uuid::new_v4().simple().to_string()[..8].to_string();
        let pg_image = self.postgres_image_of(name).await;
        self.run_in_env(
            name,
            &format!("odoo-{name}-backup-{short}"),
            &pg_image,
            [
                vec![
                    format!("HOST={}", db_name(name)),
                    format!("PGPASSWORD={db_password}"),
                    format!("DIR={dir}"),
                ],
                extra,
            ]
            .concat(),
            &format!("{WAIT_PG}{script}"),
            mounts,
            Duration::from_secs(3600),
        )
        .await
    }

    /// Writes the backup `id` of environment `env_id`; the last line is `SIZE_KB <n>`.
    pub async fn backup(
        &self,
        name: &str,
        db_password: &str,
        env_id: Uuid,
        id: Uuid,
    ) -> Result<(i64, String), bollard::errors::Error> {
        let mounts = vec![
            format!("{}-data:/data:ro", odoo_name(name)),
            format!("{VOLUME}:/backups"),
        ];
        self.backup_helper(
            name,
            db_password,
            format!("/backups/{env_id}/{id}"),
            BACKUP,
            vec![],
            mounts,
        )
        .await
    }

    /// Names of repo modules that environment `name` could not load if it got `source`'s data.
    pub async fn blocked_modules(
        &self,
        name: &str,
        source: &str,
        odoo_version: &str,
    ) -> Result<Vec<String>, bollard::errors::Error> {
        let short = Uuid::new_v4().simple().to_string()[..8].to_string();
        let (code, out) = self
            .run_helper(
                &format!("odoo-{name}-compat-{short}"),
                &format!("odoo:{odoo_version}"),
                vec![format!("SERIES={odoo_version}"), format!("PY={BLOCKED_PY}")],
                r#"python3 -c "$PY""#,
                vec![
                    format!("{}:/target:ro", super::addons_volume(name)),
                    format!("{}:/source:ro", super::addons_volume(source)),
                ],
                Duration::from_secs(600),
            )
            .await?;
        if code != 0 {
            return Err(bollard::errors::Error::IOError {
                err: std::io::Error::other(format!("no se pudo revisar el codigo: {out}")),
            });
        }
        Ok(out
            .lines()
            .filter_map(|l| l.strip_prefix("BLOCKED "))
            .map(String::from)
            .collect())
    }

    /// Replaces the data of environment `name` with a backup. Its Odoo must be stopped.
    pub async fn restore(
        &self,
        name: &str,
        db_password: &str,
        source_env: Uuid,
        id: Uuid,
        blocked: &[String],
    ) -> Result<(i64, String), bollard::errors::Error> {
        let mounts = vec![
            format!("{}-data:/data", odoo_name(name)),
            format!("{VOLUME}:/backups:ro"),
        ];
        let env = vec![format!("BLOCKED={}", blocked.join("\n"))];
        self.backup_helper(
            name,
            db_password,
            format!("/backups/{source_env}/{id}"),
            RESTORE,
            env,
            mounts,
        )
        .await
    }

    /// Deletes the files of one backup, or of every backup of the environment.
    pub async fn delete_backup_files(&self, env_id: Uuid, id: Option<Uuid>) -> Result<(), bollard::errors::Error> {
        let path = match id {
            Some(id) => format!("/backups/{env_id}/{id}"),
            None => format!("/backups/{env_id}"),
        };
        let short = Uuid::new_v4().simple().to_string()[..8].to_string();
        self.run_helper(
            &format!("odoo-panel-rmbackup-{short}"),
            &self.config.postgres_image.clone(),
            vec![format!("DIR={path}")],
            r#"rm -rf "$DIR""#,
            vec![format!("{VOLUME}:/backups")],
            Duration::from_secs(300),
        )
        .await?;
        Ok(())
    }
}
