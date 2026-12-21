//! Commands inside the running containers of an environment, and their resource usage.

use super::{db_name, odoo_name, Orchestrator};
use bollard::{
    container::{LogOutput, MemoryStatsStats, Stats, StatsOptions},
    errors::Error,
    exec::{CreateExecOptions, StartExecResults},
};
use futures_util::{Stream, StreamExt};
use std::{pin::Pin, time::Duration};
use tokio::io::{AsyncWrite, AsyncWriteExt};

pub struct Shell {
    pub exec_id: String,
    pub output: Pin<Box<dyn Stream<Item = Result<LogOutput, Error>> + Send>>,
    pub input: Pin<Box<dyn AsyncWrite + Send>>,
}

#[derive(serde::Serialize)]
pub struct Usage {
    /// 100 is one full core.
    pub cpu: f64,
    pub memory_mb: f64,
    pub memory_limit_mb: f64,
}

fn usage(s: &Stats) -> Usage {
    let cpu_delta = s
        .cpu_stats
        .cpu_usage
        .total_usage
        .saturating_sub(s.precpu_stats.cpu_usage.total_usage) as f64;
    let system = s
        .cpu_stats
        .system_cpu_usage
        .unwrap_or(0)
        .saturating_sub(s.precpu_stats.system_cpu_usage.unwrap_or(0));
    let cpus = s.cpu_stats.online_cpus.unwrap_or(1) as f64;
    let cpu = if system > 0 {
        cpu_delta / system as f64 * cpus * 100.0
    } else {
        0.0
    };
    // File cache is reclaimable, so it does not count as used (same as `docker stats`).
    let cache = match s.memory_stats.stats {
        Some(MemoryStatsStats::V1(v)) => v.total_inactive_file,
        Some(MemoryStatsStats::V2(v)) => v.inactive_file,
        None => 0,
    };
    let mb = |b: u64| b as f64 / 1_048_576.0;
    Usage {
        cpu,
        memory_mb: mb(s.memory_stats.usage.unwrap_or(0).saturating_sub(cache)),
        memory_limit_mb: mb(s.memory_stats.limit.unwrap_or(0)),
    }
}

impl Orchestrator {
    /// Usage of one container; `None` when it is not running.
    async fn usage_of(&self, container: &str) -> Option<Usage> {
        let options = StatsOptions {
            stream: false,
            one_shot: false,
        };
        let stats = self.docker.stats(container, Some(options)).next().await?.ok()?;
        stats.memory_stats.usage?;
        Some(usage(&stats))
    }

    pub async fn odoo_usage(&self, name: &str) -> Option<Usage> {
        self.usage_of(&odoo_name(name)).await
    }

    pub async fn db_usage(&self, name: &str) -> Option<Usage> {
        self.usage_of(&db_name(name)).await
    }

    /// Runs `sh -c script sh args...` and returns (exit code, stdout, stderr). `stdin` is sent as is,
    /// so the script has to know how much to read.
    pub async fn exec(
        &self,
        container: &str,
        script: &str,
        args: &[&str],
        stdin: Option<&[u8]>,
        user: Option<&str>,
    ) -> Result<(i64, Vec<u8>, String), Error> {
        let mut cmd = vec!["sh".to_string(), "-c".into(), script.into(), "sh".into()];
        cmd.extend(args.iter().map(|a| a.to_string()));
        let options = CreateExecOptions {
            cmd: Some(cmd),
            user: user.map(String::from),
            attach_stdin: Some(stdin.is_some()),
            attach_stdout: Some(true),
            attach_stderr: Some(true),
            ..Default::default()
        };
        let exec = self.docker.create_exec(container, options).await?;
        let mut out = Vec::new();
        let mut err = Vec::new();
        let run = async {
            if let StartExecResults::Attached { mut output, mut input } = self.docker.start_exec(&exec.id, None).await?
            {
                if let Some(data) = stdin {
                    input.write_all(data).await?;
                    input.flush().await?;
                }
                while let Some(item) = output.next().await {
                    match item? {
                        LogOutput::StdErr { message } => err.extend_from_slice(&message),
                        other => out.extend_from_slice(&other.into_bytes()),
                    }
                }
            }
            Ok::<_, Error>(())
        };
        match tokio::time::timeout(Duration::from_secs(60), run).await {
            Ok(r) => r?,
            Err(_) => return Ok((124, out, "se agoto el tiempo".into())),
        }
        let code = self.docker.inspect_exec(&exec.id).await?.exit_code.unwrap_or(-1);
        Ok((code, out, String::from_utf8_lossy(&err).into_owned()))
    }

    pub async fn odoo_exec(
        &self,
        name: &str,
        script: &str,
        args: &[&str],
        stdin: Option<&[u8]>,
        user: Option<&str>,
    ) -> Result<(i64, Vec<u8>, String), Error> {
        self.exec(&odoo_name(name), script, args, stdin, user).await
    }

    /// Total size of the environment's databases in bytes.
    pub async fn database_bytes(&self, name: &str) -> Option<u64> {
        let query = "psql -U odoo -d postgres -Atc \"select coalesce(sum(pg_database_size(datname)),0) \
                     from pg_database where not datistemplate and datname <> 'postgres'\"";
        let (code, out, _) = self.exec(&db_name(name), query, &[], None, None).await.ok()?;
        (code == 0).then(|| String::from_utf8_lossy(&out).trim().parse().ok())?
    }

    /// Interactive bash in the Odoo container, with psql already pointing at its database server.
    pub async fn open_shell(&self, name: &str, db_password: &str) -> Result<Shell, Error> {
        self.open_session(name, db_password, vec!["/bin/bash".to_string()], true)
            .await
    }

    /// One command run through bash in the Odoo container, for SSH `exec` requests. Without a terminal
    /// its output and errors come apart, as they do with ssh.
    pub async fn open_command(&self, name: &str, db_password: &str, command: &str, tty: bool) -> Result<Shell, Error> {
        let cmd = vec!["/bin/bash".to_string(), "-c".into(), command.into()];
        self.open_session(name, db_password, cmd, tty).await
    }

    async fn open_session(&self, name: &str, db_password: &str, cmd: Vec<String>, tty: bool) -> Result<Shell, Error> {
        let options = CreateExecOptions {
            cmd: Some(cmd),
            env: Some(vec![
                "TERM=xterm-256color".into(),
                format!("PGHOST={}", db_name(name)),
                "PGUSER=odoo".into(),
                format!("PGPASSWORD={db_password}"),
                "PGDATABASE=postgres".into(),
                "LC_ALL=C.UTF-8".into(),
            ]),
            working_dir: Some("/mnt/extra-addons".into()),
            attach_stdin: Some(true),
            attach_stdout: Some(true),
            attach_stderr: Some(true),
            tty: Some(tty),
            ..Default::default()
        };
        let exec = self.docker.create_exec(&odoo_name(name), options).await?;
        match self.docker.start_exec(&exec.id, None).await? {
            StartExecResults::Attached { output, input } => Ok(Shell {
                exec_id: exec.id,
                output,
                input,
            }),
            StartExecResults::Detached => Err(Error::IOError {
                err: std::io::Error::other("la terminal no se pudo conectar"),
            }),
        }
    }

    /// How a command started with `open_command` ended; `None` while it still runs.
    pub async fn exit_code(&self, exec_id: &str) -> Option<i64> {
        self.docker.inspect_exec(exec_id).await.ok()?.exit_code
    }
    pub async fn resize_shell(&self, exec_id: &str, cols: u16, rows: u16) {
        let size = bollard::exec::ResizeExecOptions {
            width: cols,
            height: rows,
        };
        self.docker.resize_exec(exec_id, size).await.ok();
    }
}
