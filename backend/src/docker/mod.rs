use crate::config::Config;
use bollard::{
    container::{
        Config as ContainerConfig, CreateContainerOptions, LogOutput, LogsOptions, RemoveContainerOptions,
        RestartContainerOptions, StartContainerOptions, StopContainerOptions, WaitContainerOptions,
    },
    image::CreateImageOptions,
    models::{HostConfig, RestartPolicy, RestartPolicyNameEnum},
    network::{CreateNetworkOptions, InspectNetworkOptions},
    volume::RemoveVolumeOptions,
    Docker,
};
use futures_util::StreamExt;
use std::{collections::HashMap, time::Duration};

pub fn odoo_name(name: &str) -> String {
    format!("odoo-{name}")
}

/// Odoo 19 and later no longer load demo data by default, so they do not take the flag.
fn without_demo_flag(odoo_version: &str) -> &'static str {
    if crate::config::odoo_major(odoo_version) >= 19 {
        ""
    } else {
        "--without-demo=all"
    }
}

pub fn db_name(name: &str) -> String {
    format!("odoo-{name}-db")
}

pub fn addons_volume(name: &str) -> String {
    format!("odoo-{name}-addons")
}

// Odoo only scans direct children of an addons dir: single-module repos live in
// /mnt/extra-addons itself, collection repos (modules in subfolders) are added as extra paths, and
// so is the folder of any module found deeper (apps/odoo/addons/<module> in a monorepo).
const ODOO_START_SCRIPT: &str = r#"AP=/mnt/extra-addons
for d in /mnt/extra-addons/*/; do
  if [ -d "$d" ] && [ ! -f "${d}__manifest__.py" ]; then AP="$AP,${d%/}"; fi
done
DEEP=$(python3 - <<'PY'
import os
BASE = '/mnt/extra-addons'
CFG = BASE + '/.panel-addons'
found = set()
def want(top):
    try:
        with open(os.path.join(CFG, top)) as f:
            return [top] + [p for p in f.read().strip().split('/') if p]
    except OSError:
        return None
def allowed(rel):
    parts = [p for p in rel.split(os.sep) if p and p != '.']
    if not parts:
        return True
    w = want(parts[0])
    return w is None or parts[:len(w)] == w[:len(parts)]
for root, dirs, files in os.walk(BASE):
    rel = os.path.relpath(root, BASE)
    dirs[:] = [d for d in dirs if not d.startswith('.') and d != 'node_modules' and allowed(os.path.join(rel, d))]
    if '__manifest__.py' in files:
        parts = [p for p in rel.split(os.sep) if p and p != '.']
        w = want(parts[0]) if parts else None
        if w is None or len(parts) >= len(w):
            found.add(os.path.dirname(root))
            dirs[:] = []
print(' '.join(sorted(found)))
PY
)
for p in $DEEP; do
  case ",$AP," in *",$p,"*) ;; *) AP="$AP,$p" ;; esac
done
SW=""
if [ -d /opt/odoo-panel/odoo_panel_connect ]; then
  AP="$AP,/opt/odoo-panel"
  SW="base,web,odoo_panel_connect"
  if [ -d /usr/lib/python3/dist-packages/odoo/addons/rpc ]; then SW="base,rpc,web,odoo_panel_connect"; fi
fi
{ grep -v -e '^admin_passwd' -e '^addons_path' -e '^server_wide_modules' -e '^proxy_mode' -e '^list_db' /etc/odoo/odoo.conf; echo "list_db = False"; echo "admin_passwd = $ADMIN_PASSWD"; echo "addons_path = $AP"; if [ -n "$SW" ]; then echo "server_wide_modules = $SW"; fi; if [ -n "$PROXY_MODE" ]; then echo "proxy_mode = True"; fi; } > /tmp/odoo.conf && cat /tmp/odoo.conf > /etc/odoo/odoo.conf && exec /entrypoint.sh odoo"#;

// Finds installable modules under /mnt/extra-addons. Every repo contributes to the addons paths
// (so dependencies across repos resolve); only modules under $SCOPE (a repo dir) are installed.
const DISCOVER_PY: &str = r#"
import ast, os
scope = os.environ.get('SCOPE', '')
mods, paths, bad, depends = [], set(), [], {}
BASE = '/mnt/extra-addons'
def want(top):
    # A repo can name the folder that holds its modules (see GIT_SCRIPT); otherwise it is searched whole.
    try:
        with open(os.path.join(BASE, '.panel-addons', top)) as f:
            return [top] + [p for p in f.read().strip().split('/') if p]
    except OSError:
        return None
def allowed(rel):
    parts = [p for p in rel.split(os.sep) if p and p != '.']
    if not parts:
        return True
    w = want(parts[0])
    return w is None or parts[:len(w)] == w[:len(parts)]
for root, dirs, files in os.walk(BASE):
    rel = os.path.relpath(root, BASE)
    dirs[:] = [d for d in dirs if not d.startswith('.') and d != 'node_modules' and allowed(os.path.join(rel, d))]
    if '__manifest__.py' in files:
        parts = [p for p in rel.split(os.sep) if p and p != '.']
        w = want(parts[0]) if parts else None
        if w is not None and len(parts) < len(w):
            # Above the configured folder: not a module of this repo, keep looking inside.
            continue
        try:
            with open(os.path.join(root, '__manifest__.py')) as f:
                manifest = ast.literal_eval(f.read())
        except Exception as e:
            bad.append('MANIFEST_ERROR %s: %s' % (os.path.relpath(root, '/mnt/extra-addons'), e))
        else:
            if manifest.get('installable', True):
                top = os.path.relpath(root, '/mnt/extra-addons').split(os.sep)[0]
                if not scope or top == scope:
                    mods.append(os.path.basename(root))
                paths.add(os.path.dirname(root))
                depends[os.path.basename(root)] = manifest.get('depends', [])
        dirs[:] = []
for b in bad:
    print(b)
print('MODS=' + ','.join(sorted(set(mods))))
print('PATHS=' + ','.join(sorted(paths)))
need, todo, done = set(), list(mods), set()
while todo:
    module = todo.pop()
    if module in done:
        continue
    done.add(module)
    for dep in depends.get(module, []):
        if dep in depends:
            todo.append(dep)
        else:
            need.add(dep)
print('DEPS=' + ','.join(sorted(need)))
"#;

// Installs every module of the checked-out branch into a throwaway database on the
// instance's Postgres and drops it afterwards. Exit codes: 3 no modules, 4 bad manifest, 5 db down.
const BUILD_SCRIPT: &str = r#"export PGPASSWORD="$PASSWORD"
OUT=$(python3 -c "$DISCOVER_PY")
if echo "$OUT" | grep -q '^MANIFEST_ERROR'; then
  echo "$OUT" | grep '^MANIFEST_ERROR'
  exit 4
fi
MODS=$(echo "$OUT" | sed -n 's/^MODS=//p')
APATH=$(echo "$OUT" | sed -n 's/^PATHS=//p')
if [ -z "$MODS" ]; then
  echo "NO_MODULES: no se encontro ningun modulo instalable (__manifest__.py)${SCOPE:+ en $SCOPE}"
  exit 3
fi
echo "Modulos a instalar: $MODS"
n=0
until pg_isready -h "$HOST" -U "$USER" >/dev/null 2>&1; do
  n=$((n + 1))
  if [ "$n" -ge 15 ]; then
    echo "DB_UNAVAILABLE: la base de datos temporal del build no arranco a tiempo; intenta de nuevo"
    exit 5
  fi
  sleep 2
done
DEPS=$(echo "$OUT" | sed -n 's/^DEPS=//p')
DEPS=${DEPS:-base}
export LANG=C.UTF-8 LC_ALL=C.UTF-8
# Odoo's own modules that the repo needs are installed once and reused by later builds.
CACHE=/var/lib/odoo/build-cache
FS=/var/lib/odoo/filestore
KEY=$({ odoo --version; echo "$DEPS"; } | sha1sum | cut -c1-16)
drop() {
  psql -h "$HOST" -U "$USER" -d postgres -c "DROP DATABASE IF EXISTS \"$DBN\"" >/dev/null 2>&1
  rm -rf "$FS/$DBN"
}
mkdir -p "$CACHE" "$FS"
drop
if [ -f "$CACHE/$KEY.sql" ]; then
  echo "Dependencias ya preparadas: se reutilizan"
  createdb -h "$HOST" -U "$USER" "$DBN" && psql -h "$HOST" -U "$USER" -d "$DBN" -q -f "$CACHE/$KEY.sql" >/dev/null 2>&1
  [ -d "$CACHE/$KEY.fs" ] && cp -a "$CACHE/$KEY.fs" "$FS/$DBN"
  n=$(psql -h "$HOST" -U "$USER" -d "$DBN" -Atc "select count(*) from ir_module_module where state = 'installed'")
  if [ "${n:-0}" -lt 1 ]; then
    rm -rf "$CACHE/$KEY.sql" "$CACHE/$KEY.fs"
    drop
    echo "DB_UNAVAILABLE: las dependencias guardadas estaban danadas y se borraron; vuelve a construir"
    exit 5
  fi
else
  echo "Primera vez con estas dependencias: se instalan y se guardan para los siguientes builds"
  # Core addons only, so nothing from the repo ends up in what is reused.
  odoo -d "$DBN" -i "$DEPS" --stop-after-init --addons-path=/usr/lib/python3/dist-packages/odoo/addons \
    --db_host="$HOST" --db_user="$USER" --db_password="$PASSWORD"
  RC=$?
  if [ "$RC" -ne 0 ]; then drop; exit "$RC"; fi
  if pg_dump -h "$HOST" -U "$USER" --no-owner "$DBN" > "$CACHE/$KEY.tmp"; then
    rm -rf "$CACHE/$KEY.fs"
    [ -d "$FS/$DBN" ] && cp -a "$FS/$DBN" "$CACHE/$KEY.fs"
    mv "$CACHE/$KEY.tmp" "$CACHE/$KEY.sql"
  fi
fi
EXTRA=""
if [ "$RUN_TESTS" = "1" ]; then
  EXTRA="--test-enable --test-tags=$(echo "$MODS" | sed 's#^#/#; s#,#,/#g')"
fi
odoo -d "$DBN" -i "$MODS" --stop-after-init --addons-path="$APATH" \
  --db_host="$HOST" --db_user="$USER" --db_password="$PASSWORD" $EXTRA
RC=$?
if [ "$RC" -eq 0 ]; then
  psql -h "$HOST" -U "$USER" -d "$DBN" -Atc "select name from ir_module_module where state = 'installed'" > /tmp/ok
  lost=$(echo "$MODS" | tr ',' '\n' | grep -Fxv -f /tmp/ok | paste -sd, -)
  if [ -n "$lost" ]; then
    echo "MODULOS_NO_CARGAN: $lost. Odoo los omitio: revisa 'version' en su __manifest__.py y sus dependencias"
    RC=1
  fi
fi
drop
exit $RC"#;

// Copies all Odoo databases and filestores from one environment to another (staging <- production).
const COPY_SCRIPT: &str = r#"set -e
set -o pipefail
wait_pg() {
  n=0
  until PGPASSWORD="$2" pg_isready -h "$1" -U odoo >/dev/null 2>&1; do
    n=$((n + 1))
    if [ "$n" -ge 30 ]; then echo "DB_UNAVAILABLE: $1 no responde"; exit 5; fi
    sleep 2
  done
}
wait_pg "$SRC" "$SRC_PW"
wait_pg "$DST" "$DST_PW"
DBS=$(PGPASSWORD="$SRC_PW" psql -h "$SRC" -U odoo -d postgres -Atc "select datname from pg_database where not datistemplate and datname <> 'postgres' and datname not like 'zz_predeploy_%' order by 1")
if [ -z "$DBS" ]; then
  echo "NO_DATABASES: produccion todavia no tiene ninguna base de datos; crea una en Odoo primero"
  exit 6
fi
for db in $DBS; do
  case "$db" in *[!A-Za-z0-9_.-]*) echo "nombre de base no soportado: $db"; exit 7;; esac
  echo "copiando la base $db..."
  PGPASSWORD="$DST_PW" psql -h "$DST" -U odoo -d postgres -qc "DROP DATABASE IF EXISTS \"$db\" WITH (FORCE)"
  PGPASSWORD="$DST_PW" createdb -h "$DST" -U odoo "$db"
  PGPASSWORD="$SRC_PW" pg_dump -h "$SRC" -U odoo --no-owner "$db" | PGPASSWORD="$DST_PW" psql -h "$DST" -U odoo -q -d "$db" -v ON_ERROR_STOP=1 >/dev/null
  if [ -d "/src/filestore/$db" ]; then
    mkdir -p /dst/filestore
    rm -rf "/dst/filestore/$db"
    cp -a "/src/filestore/$db" "/dst/filestore/$db"
    echo "filestore de $db copiado"
  fi
done
echo "COPY_OK $DBS""#;

const NEUTRALIZE_SCRIPT: &str = r#"for db in $DBS; do
  echo "neutralizando $db..."
  odoo neutralize -d "$db" --db_host="$HOST" --db_user="$USER" --db_password="$PASSWORD" || exit 1
done
echo NEUTRALIZE_OK"#;

// Updates the installed modules that belong to the deployed repos ($DIRS) in every database.
// Each database is cloned first; if any update fails, all of them go back to the clone.
// Exit codes: 1 update failed (databases restored), 8 a restore failed.
const UPGRADE_SCRIPT: &str = r#"export PGPASSWORD="$PASSWORD" LANG=C.UTF-8 LC_ALL=C.UTF-8
sql() { psql -h "$HOST" -U "$USER" -v ON_ERROR_STOP=1 -At -d "$1" -c "$2"; }
: > /tmp/mods
n=0
until pg_isready -h "$HOST" -U "$USER" >/dev/null 2>&1; do
  n=$((n + 1))
  if [ "$n" -ge 30 ]; then echo "DB_UNAVAILABLE: la base de datos no responde"; exit 1; fi
  sleep 2
done
n=0
for d in $DIRS; do
  SCOPE="$d" python3 -c "$DISCOVER_PY" | sed -n 's/^MODS=//p' | tr ',' '\n' | grep . >> /tmp/mods
done
APATH=$(python3 -c "$DISCOVER_PY" | sed -n 's/^PATHS=//p')
DBS=$(sql postgres "select datname from pg_database where not datistemplate and datname <> 'postgres' and datname not like 'zz_predeploy_%' order by 1") || { echo "DB_UNAVAILABLE: la base de datos no responde"; exit 1; }
: > /tmp/done
restore() {
  rc=1
  while read -r db bak; do
    echo "restaurando $db..."
    sql postgres "DROP DATABASE IF EXISTS \"$db\" WITH (FORCE)" >/dev/null && sql postgres "ALTER DATABASE \"$bak\" RENAME TO \"$db\"" >/dev/null || { echo "NO SE PUDO RESTAURAR $db; el respaldo es $bak"; rc=8; }
  done < /tmp/done
  exit $rc
}
n=0
for db in $DBS; do
  case "$db" in *[!A-Za-z0-9_.-]*) echo "nombre de base no soportado, se omite: $db"; continue;; esac
  have=$(sql "$db" "select name from ir_module_module where state in ('installed','to upgrade')" 2>/dev/null) || continue
  if [ "$MODE" = sync ]; then
    echo "$have" > /tmp/have
    upd=$(echo "$have" | grep -Fx -f /tmp/mods | paste -sd, -)
    new=$(sort -u /tmp/mods | grep -Fxv -f /tmp/have | paste -sd, -)
    UP="$upd${upd:+${new:+,}}$new"
    if [ -z "$UP" ]; then echo "$db: nada que actualizar"; continue; fi
    FLAG=sync
  elif [ "$MODE" = install ]; then
    echo "$have" > /tmp/have
    UP=$(sort -u /tmp/mods | grep -Fxv -f /tmp/have | paste -sd, -)
    FLAG=-i
    if [ -z "$UP" ]; then echo "$db: no hay modulos nuevos que instalar"; continue; fi
  else
    UP=$(echo "$have" | grep -Fx -f /tmp/mods | paste -sd, -)
    FLAG=-u
    if [ -z "$UP" ]; then echo "$db: no hay modulos instalados de estos repos"; continue; fi
  fi
  n=$((n + 1))
  bak="zz_predeploy_${n}_$(date +%s)"
  echo "$db: respaldando..."
  sql postgres "select pg_terminate_backend(pid) from pg_stat_activity where datname = '$db' and pid <> pg_backend_pid()" >/dev/null
  sql postgres "CREATE DATABASE \"$bak\" TEMPLATE \"$db\"" >/dev/null || { echo "no se pudo respaldar $db"; restore; }
  echo "$db $bak" >> /tmp/done
  echo "$db: $([ "$FLAG" = -i ] && echo instalando || echo actualizando) $UP"
  if [ "$FLAG" = sync ]; then ARGS="${upd:+-u $upd} ${new:+-i $new}"; else ARGS="$FLAG $UP"; fi
  odoo -d "$db" $ARGS --stop-after-init --no-http --addons-path="$APATH" \
    --db_host="$HOST" --db_user="$USER" --db_password="$PASSWORD" || { echo "fallo en $db; queda como estaba"; restore; }
  sql "$db" "select name from ir_module_module where state = 'installed'" > /tmp/ok
  lost=$(echo "$have" | grep -Fx -f /tmp/mods | grep -Fxv -f /tmp/ok | paste -sd, -)
  if [ -n "$lost" ]; then
    echo "MODULOS_NO_CARGAN: $lost. El codigo de esta rama no puede cargarlos en esta version de Odoo (revisa 'version' en su __manifest__.py); $db queda como estaba"
    restore
  fi
  skipped=$(echo "$UP" | tr ',' '\n' | grep . | grep -Fxv -f /tmp/ok | paste -sd, -)
  if [ -n "$skipped" ]; then echo "AVISO: no se instalaron: $skipped"; fi
done
while read -r db bak; do sql postgres "DROP DATABASE IF EXISTS \"$bak\"" >/dev/null; done < /tmp/done
echo UPGRADE_OK"#;

const CONNECT_ADDON: &str = include_str!("connect_addon.py");
const PANEL_VOLUME: &str = "odoo-panel-addon";
const PANEL_MOUNT: &str = "/opt/odoo-panel";

const PANEL_SCRIPT: &str = r#"set -e
M=/p/odoo_panel_connect
mkdir -p "$M"
printf '%s' "$CONTROLLER" > "$M/controller.py"
echo 'from . import controller' > "$M/__init__.py"
echo "{'name': 'Odoo Panel Connect', 'depends': ['web'], 'license': 'LGPL-3', 'installable': True}" > "$M/__manifest__.py""#;

// Creates the environment's first database and sets the administrator's credentials.
// Exit codes: 6 a database already exists.
const DATABASE_SCRIPT: &str = r#"export PGPASSWORD="$PASSWORD" LANG=C.UTF-8 LC_ALL=C.UTF-8
n=0
until pg_isready -h "$HOST" -U "$USER" >/dev/null 2>&1; do
  n=$((n + 1))
  if [ "$n" -ge 30 ]; then echo "DB_UNAVAILABLE: la base de datos no responde"; exit 5; fi
  sleep 2
done
DBS=$(psql -h "$HOST" -U "$USER" -d postgres -Atc "select datname from pg_database where not datistemplate and datname <> 'postgres'") || exit 5
if [ -n "$DBS" ]; then
  echo "DB_EXISTS: este entorno ya tiene una base de datos ($DBS)"
  exit 6
fi
CONN="--db_host=$HOST --db_user=$USER --db_password=$PASSWORD"
fail() {
  psql -h "$HOST" -U "$USER" -d postgres -qc "DROP DATABASE IF EXISTS \"$DBN\" WITH (FORCE)"
  exit 1
}
odoo -d "$DBN" -i base --stop-after-init --no-http --load-language="$DBLANG" $NODEMO $CONN || fail
echo "$SETUP_PY" | odoo shell -d "$DBN" --no-http $CONN || fail
echo DB_OK"#;

const SETUP_PY: &str = r#"
import os
user = env.ref('base.user_admin')
login = os.environ['ADMIN_LOGIN']
user.write({'login': login, 'email': login, 'password': os.environ['ADMIN_PW'], 'lang': os.environ['DBLANG']})
env.cr.commit()
"#;

/// Shell that makes a checkout's git configuration the panel's own. Whoever has a shell in an
/// environment can edit `.git/config`, and git obeys it: `url.<x>.insteadOf` or a changed remote send
/// the token (an HTTP header) to another host, and a `filter.<x>.clean` command runs with the token
/// in its environment. Every script that carries the token starts with this.
macro_rules! git_safe_config {
    () => {
        r#"export GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null
safe_config() {
  [ -d "$1/.git" ] || return 0
  printf '[core]\n\trepositoryformatversion = 0\n\tfilemode = false\n\tbare = false\n' > "$1/.git/config"
  rm -f "$1/.git/info/attributes"
}
"#
    };
}

mod backup;
pub mod exec;
pub mod git;
mod limits;
mod networks;
mod offsite;
mod proxy;
mod upgrade;

const GIT_IMAGE: &str = "alpine/git:latest";

/// What `run_git_deploy` fetches and where it puts it.
#[derive(Clone, Copy)]
pub struct GitCheckout<'a> {
    /// Addons volume that receives the code.
    pub volume: &'a str,
    /// Environment the helper container is named after.
    pub name: &'a str,
    pub repo_url: &'a str,
    pub branch: &'a str,
    /// Branch to use when `branch` does not exist in the repo.
    pub fallback: Option<&'a str>,
    /// With `branch` missing, leave an existing checkout alone even if it came from another branch.
    pub keep_cloned: bool,
    /// Folder inside the volume.
    pub dir: &'a str,
    pub token: Option<&'a str>,
    /// Folder of the repo that holds its modules; None looks through the whole repo.
    pub addons_dir: Option<&'a str>,
}

// Token goes in an HTTP header via argv (never in the remote URL / .git/config).
const GIT_SCRIPT: &str = concat!(
    "set -e\n",
    git_safe_config!(),
    r#"cd /mnt/extra-addons
safe_config "$DIR"
HDR=""
if [ -n "$GIT_TOKEN" ]; then
  HDR="Authorization: Basic $(printf 'x-access-token:%s' "$GIT_TOKEN" | base64 | tr -d '\n')"
fi
retry() {
  n=0
  until "$@"; do
    n=$((n + 1))
    [ "$n" -ge 3 ] && return 1
    echo "reintentando ($n/2)..."
    sleep 3
  done
}
KEEP=""
if [ -n "$FALLBACK" ] && [ "$FALLBACK" != "$BRANCH" ]; then
  rc=0
  git -c "http.extraheader=$HDR" ls-remote --exit-code --heads "$REPO_URL" "$BRANCH" >/dev/null 2>&1 || rc=$?
  if [ "$rc" = "2" ]; then
    # A checkout that came from that branch means it was deleted: nothing is replaced.
    if [ -d "$DIR/.git" ] &&
      { [ "$KEEP_CLONED" = "1" ] || [ "$(git -C "$DIR" rev-parse --abbrev-ref HEAD)" = "$BRANCH" ]; }; then
      echo "AVISO: la rama '$BRANCH' no existe en $DIR; se deja el codigo como esta"
      KEEP=1
    else
      echo "la rama '$BRANCH' no existe en $DIR; se usa '$FALLBACK'"
      BRANCH="$FALLBACK"
    fi
  fi
fi
if [ -n "$KEEP" ]; then
  cd "$DIR"
elif [ -d "$DIR/.git" ]; then
  cd "$DIR"
  retry git -c "http.extraheader=$HDR" fetch --depth 1 "$REPO_URL" "$BRANCH"
  # Unlike reset, this leaves the local branch named after what is checked out.
  git checkout -q -f -B "$BRANCH" FETCH_HEAD
else
  retry git -c "http.extraheader=$HDR" clone --depth 1 --branch "$BRANCH" "$REPO_URL" "$DIR"
  cd "$DIR"
fi
CFG=/mnt/extra-addons/.panel-addons
mkdir -p "$CFG"
if [ -n "$ADDONS_DIR" ]; then
  printf '%s' "$ADDONS_DIR" > "$CFG/$DIR"
else
  rm -f "$CFG/$DIR"
fi
git log -1 --format='COMMIT_INFO %an%x09%s'
git rev-parse HEAD"#
);

#[derive(Clone)]
pub struct Orchestrator {
    docker: Docker,
    config: Config,
    /// Held while a project's network is being made.
    network_lock: std::sync::Arc<tokio::sync::Mutex<()>>,
}

impl Orchestrator {
    pub fn connect(config: Config) -> anyhow::Result<Self> {
        Ok(Self {
            docker: Docker::connect_with_local_defaults()?,
            config,
            network_lock: Default::default(),
        })
    }

    async fn ensure_image(&self, image: &str) -> Result<(), bollard::errors::Error> {
        if self.docker.inspect_image(image).await.is_ok() {
            return Ok(());
        }
        let (repo, tag) = image.split_once(':').unwrap_or((image, "latest"));
        let mut stream = self.docker.create_image(
            Some(CreateImageOptions {
                from_image: repo,
                tag,
                ..Default::default()
            }),
            None,
            None,
        );
        while let Some(r) = stream.next().await {
            r?;
        }
        Ok(())
    }

    async fn ensure_network(&self) -> Result<(), bollard::errors::Error> {
        let net = &self.config.docker_network;
        if self
            .docker
            .inspect_network(net, None::<InspectNetworkOptions<String>>)
            .await
            .is_ok()
        {
            return Ok(());
        }
        self.docker
            .create_network(CreateNetworkOptions {
                name: net.as_str(),
                ..Default::default()
            })
            .await?;
        Ok(())
    }

    fn host_config(&self, network: &str, binds: Vec<String>) -> HostConfig {
        HostConfig {
            network_mode: Some(network.to_string()),
            binds: Some(binds),
            restart_policy: Some(RestartPolicy {
                name: Some(RestartPolicyNameEnum::UNLESS_STOPPED),
                maximum_retry_count: None,
            }),
            ..Default::default()
        }
    }

    pub async fn create_instance(
        &self,
        name: &str,
        odoo_version: &str,
        db_password: &str,
        admin_password: &str,
        panel_secret: &str,
        project: uuid::Uuid,
    ) -> Result<String, bollard::errors::Error> {
        let network = self.ensure_project_network(project).await?;
        let odoo_image = format!("odoo:{odoo_version}");
        let pg_image = self.config.postgres_for(odoo_version);
        self.ensure_image(&pg_image).await?;
        self.ensure_image(&odoo_image).await?;

        let db = db_name(name);

        self.docker
            .create_container(
                Some(CreateContainerOptions {
                    name: db.as_str(),
                    platform: None,
                }),
                ContainerConfig {
                    image: Some(pg_image),
                    env: Some(vec![
                        "POSTGRES_DB=postgres".into(),
                        "POSTGRES_USER=odoo".into(),
                        format!("POSTGRES_PASSWORD={db_password}"),
                    ]),
                    host_config: Some(self.limited(
                        self.host_config(&network, vec![format!("{db}-data:/var/lib/postgresql/data")]),
                        self.config.db_memory_mb,
                        0.0,
                    )),
                    ..Default::default()
                },
            )
            .await?;
        self.docker
            .start_container(&db, None::<StartContainerOptions<String>>)
            .await?;

        self.create_odoo_container(name, odoo_version, db_password, admin_password, panel_secret)
            .await?;
        self.start_odoo(name).await?;

        Ok(self.config.environment_url(name))
    }

    async fn create_odoo_container(
        &self,
        name: &str,
        odoo_version: &str,
        db_password: &str,
        admin_password: &str,
        panel_secret: &str,
    ) -> Result<(), bollard::errors::Error> {
        self.install_panel_addon(name).await?;
        // Always where its database is.
        let network = self.network_of(name).await?;
        let odoo_image = format!("odoo:{odoo_version}");
        let db = db_name(name);
        let app = odoo_name(name);
        let host = format!("{name}.{}", self.config.base_domain);

        let labels: HashMap<String, String> = [
            ("traefik.enable".to_string(), "true".to_string()),
            (format!("traefik.http.routers.{app}.rule"), format!("Host(`{host}`)")),
            (
                format!("traefik.http.services.{app}.loadbalancer.server.port"),
                "8069".to_string(),
            ),
            ("traefik.docker.network".to_string(), network.clone()),
            ("odoo-community.instance".to_string(), name.to_string()),
        ]
        .into_iter()
        .collect();

        self.docker
            .create_container(
                Some(CreateContainerOptions {
                    name: app.as_str(),
                    platform: None,
                }),
                ContainerConfig {
                    image: Some(odoo_image),
                    env: Some(vec![
                        format!("HOST={db}"),
                        "USER=odoo".into(),
                        format!("PASSWORD={db_password}"),
                        format!("ADMIN_PASSWD={admin_password}"),
                        format!("PANEL_SECRET={panel_secret}"),
                        // Behind TLS Odoo has to trust the proxy to build https addresses.
                        format!(
                            "PROXY_MODE={}",
                            if self.config.public_scheme == "https" { "1" } else { "" }
                        ),
                    ]),
                    entrypoint: Some(vec!["/bin/sh".into(), "-c".into(), ODOO_START_SCRIPT.into()]),
                    labels: Some(labels),
                    host_config: Some(self.limited(
                        self.host_config(
                            &network,
                            vec![
                                format!("{app}-data:/var/lib/odoo"),
                                format!("{}:/mnt/extra-addons", addons_volume(name)),
                                format!("{PANEL_VOLUME}:{PANEL_MOUNT}:ro"),
                            ],
                        ),
                        self.config.odoo_memory_mb,
                        self.config.odoo_cpus,
                    )),
                    ..Default::default()
                },
            )
            .await?;
        Ok(())
    }

    /// Makes the Odoo container again with today's settings (data stays in its volumes), and starts
    /// it only if asked.
    pub async fn recreate_odoo(
        &self,
        name: &str,
        odoo_version: &str,
        db_password: &str,
        admin_password: &str,
        panel_secret: &str,
        start: bool,
    ) -> Result<(), bollard::errors::Error> {
        let app = odoo_name(name);
        self.docker
            .stop_container(&app, Some(StopContainerOptions { t: 30 }))
            .await
            .ok();
        self.docker
            .remove_container(
                &app,
                Some(RemoveContainerOptions {
                    force: true,
                    ..Default::default()
                }),
            )
            .await?;
        self.create_odoo_container(name, odoo_version, db_password, admin_password, panel_secret)
            .await?;
        if start {
            self.start_odoo(name).await?;
        }
        Ok(())
    }

    /// Writes today's CONNECT module into the volume every environment shares. Odoo reads it when it
    /// starts, so the Odoo that are already running need a restart to use it.
    pub async fn refresh_panel_addon(&self) -> Result<(), bollard::errors::Error> {
        self.install_panel_addon("panel").await
    }

    async fn install_panel_addon(&self, name: &str) -> Result<(), bollard::errors::Error> {
        let short = uuid::Uuid::new_v4().simple().to_string()[..8].to_string();
        self.run_helper(
            &format!("odoo-{name}-panel-{short}"),
            GIT_IMAGE,
            vec![format!("CONTROLLER={CONNECT_ADDON}")],
            PANEL_SCRIPT,
            vec![format!("{PANEL_VOLUME}:/p")],
            Duration::from_secs(120),
        )
        .await?;
        Ok(())
    }

    /// Environments created before CONNECT existed get their Odoo container recreated (data is
    /// in volumes). Returns true when that happened, i.e. Odoo is just starting.
    pub async fn ensure_connect(
        &self,
        name: &str,
        odoo_version: &str,
        db_password: &str,
        admin_password: &str,
        panel_secret: &str,
    ) -> Result<bool, bollard::errors::Error> {
        let app = odoo_name(name);
        let info = self.docker.inspect_container(&app, None).await?;
        let mounted = info
            .mounts
            .unwrap_or_default()
            .iter()
            .any(|m| m.destination.as_deref() == Some(PANEL_MOUNT));
        if mounted {
            self.install_panel_addon(name).await?;
            return Ok(false);
        }
        self.recreate_odoo(name, odoo_version, db_password, admin_password, panel_secret, true)
            .await?;
        Ok(true)
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn create_database(
        &self,
        name: &str,
        odoo_version: &str,
        db_password: &str,
        login: &str,
        password: &str,
        lang: &str,
    ) -> Result<(i64, String), bollard::errors::Error> {
        let short = uuid::Uuid::new_v4().simple().to_string()[..8].to_string();
        let nodemo = without_demo_flag(odoo_version);
        self.run_in_env(
            name,
            &format!("odoo-{name}-createdb-{short}"),
            &format!("odoo:{odoo_version}"),
            vec![
                format!("HOST={}", db_name(name)),
                "USER=odoo".into(),
                format!("PASSWORD={db_password}"),
                format!("DBN={name}"),
                format!("ADMIN_LOGIN={login}"),
                format!("ADMIN_PW={password}"),
                format!("DBLANG={lang}"),
                format!("NODEMO={nodemo}"),
                format!("SETUP_PY={SETUP_PY}"),
            ],
            DATABASE_SCRIPT,
            vec![format!("{}-data:/var/lib/odoo", odoo_name(name))],
            Duration::from_secs(1800),
        )
        .await
    }

    pub async fn status(&self, name: &str) -> String {
        match self.docker.inspect_container(&odoo_name(name), None).await {
            Ok(c) => c
                .state
                .and_then(|s| s.status)
                .map(|s| s.to_string())
                // A container made and never started is, for the user, simply switched off.
                .map(|s| if s == "created" { "exited".into() } else { s })
                .unwrap_or_else(|| "unknown".into()),
            Err(_) => "missing".into(),
        }
    }

    pub async fn start(&self, name: &str) -> Result<(), bollard::errors::Error> {
        self.docker
            .start_container(&db_name(name), None::<StartContainerOptions<String>>)
            .await
            .ok();
        self.docker
            .start_container(&odoo_name(name), None::<StartContainerOptions<String>>)
            .await
    }

    pub async fn stop(&self, name: &str) -> Result<(), bollard::errors::Error> {
        self.docker
            .stop_container(&odoo_name(name), Some(StopContainerOptions { t: 30 }))
            .await?;
        self.docker
            .stop_container(&db_name(name), Some(StopContainerOptions { t: 30 }))
            .await
    }

    pub async fn delete_instance(&self, name: &str) -> Result<(), bollard::errors::Error> {
        let opts = RemoveContainerOptions {
            force: true,
            v: true,
            ..Default::default()
        };
        for c in [odoo_name(name), db_name(name)] {
            self.docker.remove_container(&c, Some(opts)).await.ok();
        }
        for v in [
            format!("{}-data", odoo_name(name)),
            format!("{}-data", db_name(name)),
            addons_volume(name),
        ] {
            self.docker
                .remove_volume(&v, Some(RemoveVolumeOptions { force: true }))
                .await
                .ok();
        }
        Ok(())
    }

    pub async fn logs(&self, name: &str, tail: usize) -> Result<String, bollard::errors::Error> {
        self.container_logs(&odoo_name(name), tail).await
    }

    pub async fn restart_odoo(&self, name: &str) -> Result<(), bollard::errors::Error> {
        self.docker
            .restart_container(&odoo_name(name), Some(RestartContainerOptions { t: 30 }))
            .await
    }

    pub async fn remove_volume(&self, volume: &str) {
        self.docker
            .remove_volume(volume, Some(RemoveVolumeOptions { force: true }))
            .await
            .ok();
    }

    /// Runs a throwaway container to completion, away from every environment.
    /// Returns (exit code, logs); exit 124 means it hit `timeout` and was killed.
    async fn run_helper(
        &self,
        container: &str,
        image: &str,
        env: Vec<String>,
        script: &str,
        binds: Vec<String>,
        timeout: Duration,
    ) -> Result<(i64, String), bollard::errors::Error> {
        self.run_helper_as(None, container, image, env, script, binds, timeout)
            .await
    }

    /// Same as `run_helper`, on the network of environment `env_name` so it reaches its database.
    #[allow(clippy::too_many_arguments)]
    async fn run_in_env(
        &self,
        env_name: &str,
        container: &str,
        image: &str,
        env: Vec<String>,
        script: &str,
        binds: Vec<String>,
        timeout: Duration,
    ) -> Result<(i64, String), bollard::errors::Error> {
        let network = self.network_of(env_name).await?;
        self.run_container(Some(network), None, container, image, env, script, binds, timeout)
            .await
    }

    /// Same as `run_helper`, as a given user instead of the image's default.
    #[allow(clippy::too_many_arguments)]
    async fn run_helper_as(
        &self,
        user: Option<&str>,
        container: &str,
        image: &str,
        env: Vec<String>,
        script: &str,
        binds: Vec<String>,
        timeout: Duration,
    ) -> Result<(i64, String), bollard::errors::Error> {
        self.run_container(None, user, container, image, env, script, binds, timeout)
            .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_container(
        &self,
        network: Option<String>,
        user: Option<&str>,
        container: &str,
        image: &str,
        env: Vec<String>,
        script: &str,
        binds: Vec<String>,
        timeout: Duration,
    ) -> Result<(i64, String), bollard::errors::Error> {
        self.ensure_image(image).await?;
        self.docker
            .create_container(
                Some(CreateContainerOptions {
                    name: container,
                    platform: None,
                }),
                ContainerConfig {
                    image: Some(image.to_string()),
                    user: user.map(String::from),
                    env: Some(env),
                    entrypoint: Some(vec!["/bin/sh".into(), "-c".into(), script.to_string()]),
                    host_config: Some(HostConfig {
                        network_mode: network,
                        binds: Some(binds),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )
            .await?;

        let result = async {
            self.docker
                .start_container(container, None::<StartContainerOptions<String>>)
                .await?;
            let waited = tokio::time::timeout(timeout, async {
                let mut wait = self.docker.wait_container(
                    container,
                    Some(WaitContainerOptions {
                        condition: "not-running",
                    }),
                );
                let mut exit = 0;
                while let Some(r) = wait.next().await {
                    match r {
                        Ok(resp) => exit = resp.status_code,
                        Err(bollard::errors::Error::DockerContainerWaitError { code, .. }) => exit = code,
                        Err(e) => return Err(e),
                    }
                }
                Ok(exit)
            })
            .await;
            let (exit, note) = match waited {
                Ok(r) => (r?, String::new()),
                Err(_) => (
                    124,
                    format!(
                        "\nTIMEOUT: se supero {} minutos y fue cancelado",
                        timeout.as_secs() / 60
                    ),
                ),
            };
            let out = self.container_logs(container, 20000).await?;
            Ok((exit, format!("{out}{note}")))
        }
        .await;

        self.docker
            .remove_container(
                container,
                Some(RemoveContainerOptions {
                    force: true,
                    v: true,
                    ..Default::default()
                }),
            )
            .await
            .ok();
        result
    }

    /// Installs the modules found in `volume` into a throwaway DB on a throwaway Postgres, so a
    /// build neither needs a running environment nor loads one. Exit 124 = timed out.
    #[allow(clippy::too_many_arguments)]
    pub async fn run_build(
        &self,
        name: &str,
        odoo_version: &str,
        volume: &str,
        dbn: &str,
        scope: Option<&str>,
        run_tests: bool,
        timeout: Duration,
    ) -> Result<(i64, String), bollard::errors::Error> {
        let image = format!("odoo:{odoo_version}");
        let network = self.network_of(name).await?;
        let pg_image = self.config.postgres_for(odoo_version);
        self.ensure_image(&image).await?;
        self.ensure_image(&pg_image).await?;

        let short = uuid::Uuid::new_v4().simple().to_string()[..8].to_string();
        let pg = format!("odoo-{name}-bpg-{short}");
        let pw = uuid::Uuid::new_v4().simple().to_string();
        let remove = RemoveContainerOptions {
            force: true,
            v: true,
            ..Default::default()
        };

        let started = async {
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
                            tmpfs: Some(HashMap::from([(
                                "/var/lib/postgresql/data".to_string(),
                                "rw".to_string(),
                            )])),
                            ..Default::default()
                        }),
                        ..Default::default()
                    },
                )
                .await?;
            self.docker
                .start_container(&pg, None::<StartContainerOptions<String>>)
                .await
        }
        .await;
        if let Err(e) = started {
            self.docker.remove_container(&pg, Some(remove)).await.ok();
            return Err(e);
        }

        let result = self
            .run_in_env(
                name,
                &format!("odoo-{name}-build-{short}"),
                &image,
                vec![
                    format!("HOST={pg}"),
                    "USER=odoo".into(),
                    format!("PASSWORD={pw}"),
                    format!("DBN={dbn}"),
                    format!("SCOPE={}", scope.unwrap_or("")),
                    format!("RUN_TESTS={}", if run_tests { 1 } else { 0 }),
                    format!("DISCOVER_PY={DISCOVER_PY}"),
                ],
                BUILD_SCRIPT,
                // The second volume keeps the prepared dependencies between builds.
                vec![
                    format!("{volume}:/mnt/extra-addons"),
                    format!("odoo-build-cache-{odoo_version}:/var/lib/odoo"),
                ],
                timeout,
            )
            .await;
        self.docker.remove_container(&pg, Some(remove)).await.ok();
        result
    }

    /// Copies every Odoo database (and its filestore) of `src` into `dst`, replacing what is there.
    /// On success the last output line is `COPY_OK <db> <db>...`.
    pub async fn copy_environment(
        &self,
        src: &str,
        dst: &str,
        src_pw: &str,
        dst_pw: &str,
    ) -> Result<(i64, String), bollard::errors::Error> {
        let short = uuid::Uuid::new_v4().simple().to_string()[..8].to_string();
        let pg_image = self.postgres_image_of(dst).await;
        self.run_in_env(
            dst,
            &format!("odoo-{dst}-copy-{short}"),
            &pg_image,
            vec![
                format!("SRC={}", db_name(src)),
                format!("DST={}", db_name(dst)),
                format!("SRC_PW={src_pw}"),
                format!("DST_PW={dst_pw}"),
            ],
            COPY_SCRIPT,
            vec![
                format!("{}-data:/src:ro", odoo_name(src)),
                format!("{}-data:/dst", odoo_name(dst)),
            ],
            Duration::from_secs(3600),
        )
        .await
    }

    /// Disables outgoing mail, scheduled actions and similar side effects in copied databases.
    pub async fn neutralize(
        &self,
        name: &str,
        odoo_version: &str,
        db_password: &str,
        dbs: &[String],
    ) -> Result<(i64, String), bollard::errors::Error> {
        let short = uuid::Uuid::new_v4().simple().to_string()[..8].to_string();
        self.run_in_env(
            name,
            &format!("odoo-{name}-neutralize-{short}"),
            &format!("odoo:{odoo_version}"),
            vec![
                format!("HOST={}", db_name(name)),
                "USER=odoo".into(),
                format!("PASSWORD={db_password}"),
                format!("DBS={}", dbs.join(" ")),
            ],
            NEUTRALIZE_SCRIPT,
            vec![],
            Duration::from_secs(1800),
        )
        .await
    }

    /// Replaces the contents of volume `to` with those of volume `from`.
    pub async fn mirror_volume(
        &self,
        name: &str,
        from: &str,
        to: &str,
    ) -> Result<(i64, String), bollard::errors::Error> {
        let short = uuid::Uuid::new_v4().simple().to_string()[..8].to_string();
        self.run_helper(
            &format!("odoo-{name}-snap-{short}"),
            GIT_IMAGE,
            vec![],
            "find /to -mindepth 1 -delete && cp -a /from/. /to/",
            vec![format!("{from}:/from:ro"), format!("{to}:/to")],
            Duration::from_secs(900),
        )
        .await
    }

    /// Updates the installed modules of the `dirs` repos, or with `install` adds the missing ones.
    /// Odoo must be stopped. A failure leaves the databases as they were (see `UPGRADE_SCRIPT`).
    pub async fn upgrade_modules(
        &self,
        name: &str,
        odoo_version: &str,
        db_password: &str,
        dirs: &[String],
        mode: &str,
    ) -> Result<(i64, String), bollard::errors::Error> {
        let short = uuid::Uuid::new_v4().simple().to_string()[..8].to_string();
        self.run_in_env(
            name,
            &format!("odoo-{name}-upgrade-{short}"),
            &format!("odoo:{odoo_version}"),
            vec![
                format!("HOST={}", db_name(name)),
                "USER=odoo".into(),
                format!("PASSWORD={db_password}"),
                format!("DIRS={}", dirs.join(" ")),
                format!("MODE={mode}"),
                format!("DISCOVER_PY={DISCOVER_PY}"),
            ],
            UPGRADE_SCRIPT,
            vec![
                format!("{}:/mnt/extra-addons", addons_volume(name)),
                // Attachments written during the update must land in the real filestore.
                format!("{}-data:/var/lib/odoo", odoo_name(name)),
            ],
            Duration::from_secs(1800),
        )
        .await
    }

    pub async fn start_db(&self, name: &str) -> Result<(), bollard::errors::Error> {
        self.docker
            .start_container(&db_name(name), None::<StartContainerOptions<String>>)
            .await
    }

    pub async fn stop_db(&self, name: &str) -> Result<(), bollard::errors::Error> {
        self.docker
            .stop_container(&db_name(name), Some(StopContainerOptions { t: 30 }))
            .await
    }

    pub async fn stop_odoo(&self, name: &str) -> Result<(), bollard::errors::Error> {
        self.docker
            .stop_container(&odoo_name(name), Some(StopContainerOptions { t: 30 }))
            .await
    }

    pub async fn start_odoo(&self, name: &str) -> Result<(), bollard::errors::Error> {
        self.docker
            .start_container(&odoo_name(name), None::<StartContainerOptions<String>>)
            .await
    }

    /// Clones or updates the repo into `volume` using a throwaway git container.
    /// Returns (exit code, combined output); the last output line is the commit sha.
    pub async fn run_git_deploy(&self, checkout: &GitCheckout<'_>) -> Result<(i64, String), bollard::errors::Error> {
        let GitCheckout {
            volume,
            name,
            repo_url,
            branch,
            fallback,
            keep_cloned,
            dir,
            token,
            addons_dir,
        } = *checkout;
        self.ensure_image(GIT_IMAGE).await?;
        let helper = format!("odoo-{name}-git-{}", uuid::Uuid::new_v4().simple());
        let mut env = vec![
            format!("REPO_URL={repo_url}"),
            format!("BRANCH={branch}"),
            format!("FALLBACK={}", fallback.unwrap_or("")),
            format!("KEEP_CLONED={}", u8::from(keep_cloned)),
            format!("DIR={dir}"),
            format!("ADDONS_DIR={}", addons_dir.unwrap_or("")),
            "GIT_TERMINAL_PROMPT=0".to_string(),
        ];
        if let Some(t) = token {
            env.push(format!("GIT_TOKEN={t}"));
        }
        self.docker
            .create_container(
                Some(CreateContainerOptions {
                    name: helper.as_str(),
                    platform: None,
                }),
                ContainerConfig {
                    image: Some(GIT_IMAGE.to_string()),
                    env: Some(env),
                    entrypoint: Some(vec!["/bin/sh".into(), "-c".into(), GIT_SCRIPT.into()]),
                    host_config: Some(HostConfig {
                        binds: Some(vec![format!("{volume}:/mnt/extra-addons")]),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )
            .await?;

        let result = async {
            self.docker
                .start_container(&helper, None::<StartContainerOptions<String>>)
                .await?;
            let mut wait = self.docker.wait_container(
                &helper,
                Some(WaitContainerOptions {
                    condition: "not-running",
                }),
            );
            let mut exit = 0;
            while let Some(r) = wait.next().await {
                match r {
                    Ok(resp) => exit = resp.status_code,
                    Err(bollard::errors::Error::DockerContainerWaitError { code, .. }) => exit = code,
                    Err(e) => return Err(e),
                }
            }
            let out = self.container_logs(&helper, 200).await?;
            Ok((exit, out))
        }
        .await;

        self.docker
            .remove_container(
                &helper,
                Some(RemoveContainerOptions {
                    force: true,
                    ..Default::default()
                }),
            )
            .await
            .ok();
        result
    }

    async fn container_logs(&self, container: &str, tail: usize) -> Result<String, bollard::errors::Error> {
        let mut stream = self.docker.logs(
            container,
            Some(LogsOptions::<String> {
                stdout: true,
                stderr: true,
                tail: tail.to_string(),
                ..Default::default()
            }),
        );
        let mut out = String::new();
        while let Some(chunk) = stream.next().await {
            match chunk? {
                LogOutput::StdOut { message } | LogOutput::StdErr { message } | LogOutput::Console { message } => {
                    out.push_str(&String::from_utf8_lossy(&message))
                }
                _ => {}
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::{without_demo_flag, GIT_SCRIPT};

    /// The token must never meet a remote or a command that the checkout's own `.git/config` chose.
    #[test]
    fn git_scripts_start_from_the_panels_own_git_config() {
        let scripts = [GIT_SCRIPT, super::git::COMMIT_SCRIPT, super::git::CHANGES_SCRIPT];
        for s in scripts {
            assert!(s.contains("GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null"));
            assert!(s.contains("safe_config"));
            assert!(
                s.find("safe_config ").unwrap() < s.find("git -c").unwrap(),
                "config must be reset before any git command"
            );
            assert!(
                !s.contains(" origin "),
                "the remote comes from the panel, not from the checkout"
            );
        }
    }

    #[test]
    fn demo_data_flag_depends_on_the_odoo_version() {
        for old in ["16.0", "17.0", "18.0"] {
            assert_eq!(without_demo_flag(old), "--without-demo=all");
        }
        for new in ["19.0", "20.0", "21.0"] {
            assert_eq!(without_demo_flag(new), "");
        }
    }
}
