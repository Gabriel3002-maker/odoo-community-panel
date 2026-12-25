//! What an environment's containers may use, and bringing the ones made by an earlier version up
//! to today's settings.

use super::{db_name, odoo_name, Orchestrator};
use bollard::{container::UpdateContainerOptions, errors::Error, models::HostConfig};

/// Memory in bytes and CPU in billionths of a core, as Docker takes them. A limit of 0 is no limit,
/// and nobody gets more cores than the server has (Docker refuses the container otherwise).
fn resources(memory_mb: i64, cpus: f64, cores: usize) -> (Option<i64>, Option<i64>) {
    let memory = (memory_mb > 0).then(|| memory_mb * 1024 * 1024);
    let nano = (cpus > 0.0).then(|| (cpus.min(cores as f64) * 1e9) as i64);
    (memory, nano)
}

fn cores() -> usize {
    std::thread::available_parallelism().map_or(1, |n| n.get())
}

/// Processes and threads one container may have. Memory and CPU were limited, but a fork bomb in an
/// environment (people run their own code there) filled the server's process table all the same.
const PIDS_LIMIT: i64 = 2048;

/// What every environment container gets besides its memory and CPU limits: the process limit above
/// and `no-new-privileges`, which stops a setuid program inside it from gaining root.
fn confined(mut host: HostConfig) -> HostConfig {
    host.pids_limit = Some(PIDS_LIMIT);
    host.security_opt = Some(vec!["no-new-privileges:true".to_string()]);
    host
}

impl Orchestrator {
    pub(super) fn limited(&self, mut host: HostConfig, memory_mb: i64, cpus: f64) -> HostConfig {
        let (memory, nano) = resources(memory_mb, cpus, cores());
        host.memory = memory;
        // The same figure for memory plus swap: the limit is a limit.
        host.memory_swap = memory;
        host.nano_cpus = nano;
        confined(host)
    }

    /// Sets the limits on an environment that already exists, without restarting it.
    pub async fn apply_limits(&self, name: &str) -> Result<(), Error> {
        let wanted = [
            (odoo_name(name), self.config.odoo_memory_mb, self.config.odoo_cpus),
            (db_name(name), self.config.db_memory_mb, 0.0),
        ];
        for (container, memory_mb, cpus) in wanted {
            let (memory, nano_cpus) = resources(memory_mb, cpus, cores());
            // `no-new-privileges` cannot be changed on a container that exists; it comes with the
            // next time the panel recreates it. The process limit can.
            let options = UpdateContainerOptions::<String> {
                memory,
                memory_swap: memory,
                nano_cpus,
                pids_limit: Some(PIDS_LIMIT),
                ..Default::default()
            };
            self.docker.update_container(&container, options).await?;
        }
        Ok(())
    }

    /// Whether this Odoo container was made with an older start script than today's (database manager
    /// still open, modules in deeper folders not found...), and whether it is running. `None` if there
    /// is no such container or it is already up to date.
    pub async fn stale_start(&self, name: &str) -> Option<bool> {
        let info = self.docker.inspect_container(&odoo_name(name), None).await.ok()?;
        let script = info.config?.entrypoint.unwrap_or_default().join(" ");
        if script.ends_with(super::ODOO_START_SCRIPT) {
            return None;
        }
        Some(info.state.and_then(|s| s.running) == Some(true))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn environment_containers_are_confined() {
        let host = confined(HostConfig::default());
        assert_eq!(host.pids_limit, Some(PIDS_LIMIT));
        assert_eq!(host.security_opt, Some(vec!["no-new-privileges:true".to_string()]));
    }

    #[test]
    fn limits_are_in_docker_units_and_fit_the_server() {
        assert_eq!(resources(1536, 1.5, 4), (Some(1_610_612_736), Some(1_500_000_000)));
        assert_eq!(resources(768, 0.0, 4), (Some(805_306_368), None));
        assert_eq!(resources(0, 1.5, 1), (None, Some(1_000_000_000)));
    }
}
