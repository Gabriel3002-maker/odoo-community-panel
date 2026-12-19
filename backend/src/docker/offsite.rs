//! Taking backups out of the server: as a zip Odoo can restore (download) and to cloud storage
//! through rclone.

use super::Orchestrator;
use axum::body::Bytes;
use bollard::{
    container::{
        AttachContainerOptions, AttachContainerResults, Config as ContainerConfig, CreateContainerOptions, LogOutput,
        RemoveContainerOptions, StartContainerOptions, WaitContainerOptions,
    },
    errors::Error,
    models::{HostConfig, HostConfigLogConfig},
};
use futures_util::{Stream, StreamExt};
use std::time::Duration;
use uuid::Uuid;

const BACKUPS: &str = "odoo-panel-backups";
const CONFIGS: &str = "odoo-panel-rclone";
const RCLONE_IMAGE: &str = "rclone/rclone:latest";

// One zip per database, in the layout Odoo's database manager restores (dump.sql + filestore/).
// OUT empty: written to stdout (several databases become a zip of zips). Otherwise a directory.
const EXPORT_PY: &str = r#"
import glob, json, os, shutil, subprocess, sys, tarfile, time, zipfile
src, out, series = os.environ['SRC'], os.environ.get('OUT', ''), os.environ['SERIES']
# COMPRESS=max: the SQL (text, it shrinks a lot) goes in LZMA and the files in deflate level 9.
# Odoo restores it all the same, since it reads the zip with Python; only some tools cannot open LZMA.
maximum = os.environ.get('COMPRESS') == 'max'
dumps = sorted(glob.glob(os.path.join(src, '*.dump')))
if not dumps:
    sys.exit('este respaldo no tiene archivos')

def sql_member(z):
    info = zipfile.ZipInfo('dump.sql', time.localtime()[:6])
    info.compress_type = zipfile.ZIP_LZMA if maximum else zipfile.ZIP_DEFLATED
    return z.open(info, 'w', force_zip64=True)

def write(target, dump):
    db = os.path.basename(dump)[:-5]
    with zipfile.ZipFile(target, 'w', zipfile.ZIP_DEFLATED, allowZip64=True, compresslevel=9 if maximum else None) as z:
        z.writestr('manifest.json', json.dumps({'odoo_dump': '1', 'db_name': db, 'version': series, 'major_version': series, 'modules': {}}))
        proc = subprocess.Popen(['pg_restore', '--no-owner', '-f', '-', dump], stdout=subprocess.PIPE)
        with sql_member(z) as w:
            shutil.copyfileobj(proc.stdout, w, 1 << 20)
        if proc.wait() != 0:
            sys.exit('pg_restore fallo')
        files = os.path.join(src, db + '.files.tar.gz')
        if os.path.exists(files):
            with tarfile.open(files, 'r|gz') as tar:
                for entry in tar:
                    if entry.isfile():
                        name = os.path.normpath(entry.name)
                        with z.open('filestore/' + name, 'w', force_zip64=True) as w:
                            shutil.copyfileobj(tar.extractfile(entry), w, 1 << 20)

if out:
    shutil.rmtree(out, ignore_errors=True)
    os.makedirs(out)
    for dump in dumps:
        write(os.path.join(out, os.path.basename(dump)[:-5] + '.zip'), dump)
elif len(dumps) == 1:
    write(sys.stdout.buffer, dumps[0])
else:
    with zipfile.ZipFile(sys.stdout.buffer, 'w', zipfile.ZIP_STORED, allowZip64=True) as outer:
        for dump in dumps:
            with outer.open(os.path.basename(dump)[:-5] + '.zip', 'w', force_zip64=True) as w:
                write(w, dump)
"#;

fn short() -> String {
    Uuid::new_v4().simple().to_string()[..8].to_string()
}

impl Orchestrator {
    /// The zip of a backup, produced while it is read. An error in the stream means it is incomplete.
    pub async fn export_stream(
        &self,
        env_id: Uuid,
        id: Uuid,
        odoo_version: &str,
        maximum: bool,
    ) -> Result<impl Stream<Item = Result<Bytes, std::io::Error>> + Send + 'static, Error> {
        let image = format!("odoo:{odoo_version}");
        self.ensure_image(&image).await?;
        let name = format!("odoo-panel-export-{}", short());
        self.docker
            .create_container(
                Some(CreateContainerOptions {
                    name: name.as_str(),
                    platform: None,
                }),
                ContainerConfig {
                    image: Some(image),
                    env: Some(vec![
                        format!("SRC=/backups/{env_id}/{id}"),
                        format!("SERIES={odoo_version}"),
                        format!("COMPRESS={}", if maximum { "max" } else { "" }),
                    ]),
                    entrypoint: Some(vec!["python3".into(), "-c".into(), EXPORT_PY.into()]),
                    attach_stdout: Some(true),
                    attach_stderr: Some(true),
                    host_config: Some(HostConfig {
                        network_mode: Some("none".into()),
                        binds: Some(vec![format!("{BACKUPS}:/backups:ro")]),
                        // The output is the whole backup: Docker must not keep a copy as logs.
                        log_config: Some(HostConfigLogConfig {
                            typ: Some("none".into()),
                            config: None,
                        }),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )
            .await?;

        let docker = self.docker.clone();
        let remove = RemoveContainerOptions {
            force: true,
            v: true,
            ..Default::default()
        };
        let started = async {
            let options = AttachContainerOptions::<String> {
                stdout: Some(true),
                stderr: Some(true),
                stream: Some(true),
                ..Default::default()
            };
            let attached = docker.attach_container(&name, Some(options)).await?;
            docker
                .start_container(&name, None::<StartContainerOptions<String>>)
                .await?;
            Ok::<AttachContainerResults, Error>(attached)
        }
        .await;
        let mut attached = match started {
            Ok(a) => a,
            Err(e) => {
                docker.remove_container(&name, Some(remove)).await.ok();
                return Err(e);
            }
        };

        let (tx, rx) = tokio::sync::mpsc::channel::<Result<Bytes, std::io::Error>>(8);
        tokio::spawn(async move {
            let mut errors = Vec::new();
            let mut broken = false;
            while let Some(item) = attached.output.next().await {
                match item {
                    Ok(LogOutput::StdErr { message }) => errors.extend_from_slice(&message),
                    Ok(other) => {
                        // Fails when the download was cancelled.
                        if tx.send(Ok(other.into_bytes())).await.is_err() {
                            broken = true;
                            break;
                        }
                    }
                    Err(e) => {
                        errors.extend_from_slice(e.to_string().as_bytes());
                        break;
                    }
                }
            }
            if !broken {
                let mut wait = docker.wait_container(&name, None::<WaitContainerOptions<String>>);
                let ok = matches!(wait.next().await, Some(Ok(r)) if r.status_code == 0);
                if !ok {
                    let why = String::from_utf8_lossy(&errors).into_owned();
                    log::warn!("descarga de respaldo {id}: {why}");
                    tx.send(Err(std::io::Error::other(why))).await.ok();
                }
            }
            docker.remove_container(&name, Some(remove)).await.ok();
        });
        Ok(futures_util::stream::unfold(rx, |mut rx| async move {
            rx.recv().await.map(|item| (item, rx))
        }))
    }

    async fn rclone(
        &self,
        config: Uuid,
        script: &str,
        env: Vec<String>,
        mounts: Vec<String>,
    ) -> Result<(i64, String), Error> {
        let binds = [vec![format!("{CONFIGS}:/cfg")], mounts].concat();
        let base = vec![
            format!("RCLONE_CONFIG=/cfg/{config}.conf"),
            "RCLONE_CONTIMEOUT=20s".into(),
            "RCLONE_RETRIES=2".into(),
            "RCLONE_LOW_LEVEL_RETRIES=3".into(),
        ];
        self.run_helper(
            &format!("odoo-panel-rclone-{}", short()),
            RCLONE_IMAGE,
            [base, env].concat(),
            script,
            binds,
            Duration::from_secs(3 * 3600),
        )
        .await
    }

    /// Writes the rclone configuration of a project and checks that the folder can be used.
    /// The file is only kept when the check passes.
    pub async fn save_storage(
        &self,
        project: Uuid,
        config: &str,
        password: Option<(&str, &str)>,
        folder: &str,
    ) -> Result<(i64, String), Error> {
        let mut env = vec![format!("CONTENT={config}"), format!("FOLDER={folder}")];
        if let Some((key, value)) = password {
            env.push(format!("PASSKEY={key}"));
            env.push(format!("SECRET={value}"));
        }
        // Listing is not enough to know that uploads will work, so a file is written and removed.
        self.rclone(
            project,
            r#"set -e
umask 077
new="$RCLONE_CONFIG.new"
printf '%s' "$CONTENT" > "$new"
if [ -n "$PASSKEY" ]; then
  hidden=$(printf '%s' "$SECRET" | rclone obscure -)
  printf '%s = %s\n' "$PASSKEY" "$hidden" >> "$new"
fi
export RCLONE_CONFIG="$new"
trap 'rm -f "$new"' EXIT
rclone mkdir "dest:$FOLDER"
printf 'prueba' | rclone rcat "dest:$FOLDER/.prueba-panel"
rclone deletefile "dest:$FOLDER/.prueba-panel"
mv "$new" "${new%.new}""#,
            env,
            vec![],
        )
        .await
    }

    pub async fn remove_storage(&self, project: Uuid) -> Result<(), Error> {
        self.rclone(project, r#"rm -f "$RCLONE_CONFIG""#, vec![], vec![])
            .await?;
        Ok(())
    }

    /// Uploads a backup as Odoo zips into `remote_dir`.
    pub async fn upload_backup(
        &self,
        project: Uuid,
        env_id: Uuid,
        id: Uuid,
        odoo_version: &str,
        remote_dir: &str,
    ) -> Result<(i64, String), Error> {
        let out = format!("/backups/.export/{id}");
        let result = async {
            let exported = self
                .run_helper_as(
                    Some("root"),
                    &format!("odoo-panel-export-{}", short()),
                    &format!("odoo:{odoo_version}"),
                    vec![
                        format!("SRC=/backups/{env_id}/{id}"),
                        format!("OUT={out}"),
                        format!("SERIES={odoo_version}"),
                        format!("PY={EXPORT_PY}"),
                    ],
                    r#"python3 -c "$PY""#,
                    vec![format!("{BACKUPS}:/backups")],
                    Duration::from_secs(3600),
                )
                .await?;
            if exported.0 != 0 {
                return Ok(exported);
            }
            self.rclone(
                project,
                r#"rclone copy "$SRC" "dest:$DIR" --stats-one-line"#,
                vec![format!("SRC={out}"), format!("DIR={remote_dir}")],
                vec![format!("{BACKUPS}:/backups:ro")],
            )
            .await
        }
        .await;
        self.run_helper(
            &format!("odoo-panel-rmexport-{}", short()),
            &self.config.postgres_image.clone(),
            vec![format!("DIR={out}")],
            r#"rm -rf "$DIR""#,
            vec![format!("{BACKUPS}:/backups")],
            Duration::from_secs(300),
        )
        .await
        .ok();
        result
    }

    pub async fn delete_remote(&self, project: Uuid, remote_dir: &str) -> Result<(i64, String), Error> {
        self.rclone(
            project,
            r#"rclone purge "dest:$DIR""#,
            vec![format!("DIR={remote_dir}")],
            vec![],
        )
        .await
    }
}
