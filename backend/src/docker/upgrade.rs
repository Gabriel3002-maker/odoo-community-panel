//! Trial migration to the next Odoo version with OCA's OpenUpgrade. It only ever works on a copy:
//! the environment is read, never written.

use super::{db_name, odoo_name, Orchestrator, GIT_IMAGE};
use bollard::{
    container::{Config as ContainerConfig, CreateContainerOptions, RemoveContainerOptions, StartContainerOptions},
    errors::Error,
    models::HostConfig,
};
use std::time::Duration;
use uuid::Uuid;

const FETCH_SCRIPT: &str = r#"set -e
retry() {
  n=0
  until "$@"; do
    n=$((n + 1))
    [ "$n" -ge 3 ] && return 1
    sleep 3
  done
}
cd /ou
if [ -d repo/.git ]; then
  retry git -C repo fetch -q --depth 1 origin "$VERSION"
  git -C repo reset -q --hard FETCH_HEAD
else
  rm -rf repo
  retry git clone -q --depth 1 --branch "$VERSION" https://github.com/OCA/OpenUpgrade repo
fi
echo "OpenUpgrade $VERSION: $(git -C repo rev-parse --short HEAD)""#;

// Exit codes: 6 there is no database.
const CLONE_SCRIPT: &str = r#"set -e
set -o pipefail
wait_for() {
  n=0
  until pg_isready -h "$1" -U odoo >/dev/null 2>&1; do
    n=$((n + 1))
    if [ "$n" -ge 45 ]; then echo "DB_UNAVAILABLE: $1 no responde"; exit 5; fi
    sleep 2
  done
}
wait_for "$SRC"
wait_for "$DST"
DBS=$(PGPASSWORD="$SRC_PW" psql -h "$SRC" -U odoo -d postgres -Atc "select datname from pg_database where not datistemplate and datname <> 'postgres' and datname not like 'zz_predeploy_%' order by 1")
if [ -z "$DBS" ]; then echo "NO_DATABASES: el entorno no tiene ninguna base de datos"; exit 6; fi
mkdir -p /dst/filestore
for db in $DBS; do
  case "$db" in *[!A-Za-z0-9_.-]*) echo "nombre de base no soportado: $db"; exit 7;; esac
  echo "copiando la base $db..."
  PGPASSWORD="$DST_PW" psql -h "$DST" -U odoo -d postgres -qc "CREATE DATABASE \"$db\""
  PGPASSWORD="$SRC_PW" pg_dump -h "$SRC" -U odoo -Fc "$db" | PGPASSWORD="$DST_PW" pg_restore -h "$DST" -U odoo -d "$db" --no-owner
  if [ -d "/src/filestore/$db" ]; then cp -a "/src/filestore/$db" /dst/filestore/; fi
done
# The odoo user has a different uid in each version's image; this volume is thrown away anyway.
chmod -R a+rwX /dst"#;

const MIGRATE_SCRIPT: &str = r#"export PGPASSWORD="$PASSWORD" LANG=C.UTF-8 LC_ALL=C.UTF-8 PIP_BREAK_SYSTEM_PACKAGES=1
echo "instalando openupgradelib..."
# The GitHub tarball has no git metadata to take its version number from.
export SETUPTOOLS_SCM_PRETEND_VERSION=99.0.0
n=0
until pip3 install -q --no-cache-dir --target /tmp/pylib https://github.com/OCA/openupgradelib/archive/master.tar.gz; do
  n=$((n + 1))
  [ "$n" -ge 3 ] && { echo "no se pudo instalar openupgradelib"; exit 8; }
  sleep 5
done
export PYTHONPATH=/tmp/pylib
CORE=/usr/lib/python3/dist-packages/odoo/addons
# Odoo refuses to start with a manifest of another version in its path, so only the own modules that
# are ready for this one are offered to it (as links); the rest are reported.
TARGET="$VERSION" python3 - <<'PY'
import ast, glob, os
os.makedirs('/tmp/own', exist_ok=True)
target = os.environ['TARGET']
old = []
for manifest in glob.glob('/mnt/extra-addons/*/__manifest__.py') + glob.glob('/mnt/extra-addons/*/*/__manifest__.py'):
    folder = os.path.dirname(manifest)
    name = os.path.basename(folder)
    try:
        version = str(ast.literal_eval(open(manifest, encoding='utf-8').read()).get('version', ''))
    except Exception:
        version = 'ilegible.x.x.x'
    if len(version.split('.')) > 3 and not version.startswith(target + '.'):
        old.append(name)
    elif not os.path.exists('/tmp/own/' + name):
        os.symlink(folder, '/tmp/own/' + name)
open('/tmp/old', 'w').write('\n'.join(sorted(old)))
PY
APATH=$CORE,/openupgrade/repo
if ls /tmp/own/*/__manifest__.py >/dev/null 2>&1; then APATH="$APATH,/tmp/own"; fi
DBS=$(psql -h "$HOST" -U odoo -d postgres -Atc "select datname from pg_database where not datistemplate and datname <> 'postgres' order by 1")
failed=0
: > /tmp/pending
for db in $DBS; do
  echo "== $db =="
  psql -h "$HOST" -U odoo -d "$db" -Atc "select name from ir_module_module where state = 'installed' order by 1" > /tmp/installed
  grep -Fx -f /tmp/old /tmp/installed >> /tmp/pending
  echo "migrando $db a $VERSION..."
  odoo -d "$db" -u all --stop-after-init --no-http --addons-path="$APATH" \
    --upgrade-path=/openupgrade/repo/openupgrade_scripts/scripts --load=base,web,openupgrade_framework \
    --db_host="$HOST" --db_user=odoo --db_password="$PASSWORD" || failed=1
done
PENDING=$(sort -u /tmp/pending | paste -sd, -)
[ -n "$PENDING" ] && echo "MODULOS_POR_PORTAR (instalados, sin version $VERSION): $PENDING"
if [ "$failed" != 0 ]; then echo "UPGRADE_FALLO: la migracion termino con errores; revisalos arriba"; exit 1; fi
if [ -n "$PENDING" ]; then echo "UPGRADE_INCOMPLETO: la parte estandar migro, pero falta portar tus modulos"; exit 2; fi
echo UPGRADE_TEST_OK"#;

impl Orchestrator {
    /// Copies the environment's databases to a throwaway Postgres and migrates them to `version`.
    pub async fn upgrade_test(&self, name: &str, version: &str, db_password: &str) -> Result<(i64, String), Error> {
        let short = Uuid::new_v4().simple().to_string()[..8].to_string();
        let pg = format!("odoo-{name}-upg-pg-{short}");
        let data = format!("odoo-{name}-upg-{short}");
        let scripts = format!("odoo-openupgrade-{version}");
        let pw = Uuid::new_v4().simple().to_string();

        let mut log = String::new();
        let (code, out) = self
            .run_helper(
                &format!("odoo-{name}-upg-fetch-{short}"),
                GIT_IMAGE,
                vec![format!("VERSION={version}")],
                FETCH_SCRIPT,
                vec![format!("{scripts}:/ou")],
                Duration::from_secs(900),
            )
            .await?;
        log.push_str(&out);
        if code != 0 {
            log.push_str("\nno se pudo descargar OpenUpgrade");
            return Ok((code, log));
        }

        // The copy lives on the Postgres of the target version, which is the same or newer than the
        // source's, and pg_dump of that version reads both.
        let pg_image = self.config.postgres_for(version);
        self.ensure_image(&pg_image).await?;
        let network = self.network_of(name).await?;
        let result = async {
            self.docker
                .create_container(
                    Some(CreateContainerOptions {
                        name: pg.as_str(),
                        platform: None,
                    }),
                    ContainerConfig {
                        image: Some(pg_image.clone()),
                        env: Some(vec![
                            "POSTGRES_DB=postgres".into(),
                            "POSTGRES_USER=odoo".into(),
                            format!("POSTGRES_PASSWORD={pw}"),
                        ]),
                        host_config: Some(HostConfig {
                            network_mode: Some(network.clone()),
                            ..Default::default()
                        }),
                        ..Default::default()
                    },
                )
                .await?;
            self.docker
                .start_container(&pg, None::<StartContainerOptions<String>>)
                .await?;

            let (code, out) = self
                .run_in_env(
                    name,
                    &format!("odoo-{name}-upg-copy-{short}"),
                    &pg_image,
                    vec![
                        format!("SRC={}", db_name(name)),
                        format!("SRC_PW={db_password}"),
                        format!("DST={pg}"),
                        format!("DST_PW={pw}"),
                    ],
                    CLONE_SCRIPT,
                    vec![format!("{}-data:/src:ro", odoo_name(name)), format!("{data}:/dst")],
                    Duration::from_secs(3600),
                )
                .await?;
            log.push('\n');
            log.push_str(&out);
            if code != 0 {
                return Ok((code, log));
            }

            let (code, out) = self
                .run_in_env(
                    name,
                    &format!("odoo-{name}-upg-run-{short}"),
                    &format!("odoo:{version}"),
                    vec![
                        format!("HOST={pg}"),
                        format!("PASSWORD={pw}"),
                        format!("VERSION={version}"),
                    ],
                    MIGRATE_SCRIPT,
                    vec![
                        format!("{data}:/var/lib/odoo"),
                        format!("{scripts}:/openupgrade:ro"),
                        format!("{}:/mnt/extra-addons:ro", super::addons_volume(name)),
                    ],
                    Duration::from_secs(7200),
                )
                .await?;
            log.push('\n');
            log.push_str(&out);
            Ok((code, log))
        }
        .await;

        let remove = RemoveContainerOptions {
            force: true,
            v: true,
            ..Default::default()
        };
        self.docker.remove_container(&pg, Some(remove)).await.ok();
        self.remove_volume(&data).await;
        result
    }
}
