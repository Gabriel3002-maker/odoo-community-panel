//! One network per project, so that the environments of one cannot reach those of another.
//! Without a proxy container to plug into them, everything stays on the shared network.

use super::{db_name, odoo_name, Orchestrator};
use bollard::{
    errors::Error,
    models::{EndpointSettings, Ipam, IpamConfig},
    network::{ConnectNetworkOptions, CreateNetworkOptions, DisconnectNetworkOptions, ListNetworksOptions},
};
use uuid::Uuid;

const PREFIX: &str = "oc-p-";
/// Project networks take a /24 each out of this /16. Docker's own pool runs out after about thirty
/// networks, and the installer's firewall rule needs to know where the environments are.
const SUBNET_BASE: &str = "10.201";

pub fn project_network(project: Uuid) -> String {
    format!("{PREFIX}{}", &project.simple().to_string()[..12])
}

fn subnet(n: u8) -> String {
    format!("{SUBNET_BASE}.{n}.0/24")
}

fn not_found(e: &Error) -> bool {
    matches!(e, Error::DockerResponseServerError { status_code: 404, .. })
}

impl Orchestrator {
    pub fn isolates(&self) -> bool {
        self.config.proxy_container.is_some()
    }

    /// The network the environments of a project belong to, made and joined to the proxy if needed.
    pub async fn ensure_project_network(&self, project: Uuid) -> Result<String, Error> {
        if !self.isolates() {
            self.ensure_network().await?;
            return Ok(self.config.docker_network.clone());
        }
        let name = project_network(project);
        // Two environments made at once must not pick the same subnet.
        let _guard = self.network_lock.lock().await;
        match self.docker.inspect_network::<String>(&name, None).await {
            Ok(_) => {}
            Err(e) if not_found(&e) => self.create_project_network(&name).await?,
            Err(e) => return Err(e),
        }
        self.connect_proxy(&name).await?;
        Ok(name)
    }

    async fn create_project_network(&self, name: &str) -> Result<(), Error> {
        let taken: Vec<String> = self
            .docker
            .list_networks(None::<ListNetworksOptions<String>>)
            .await?
            .into_iter()
            .filter_map(|n| n.ipam?.config)
            .flatten()
            .filter_map(|c| c.subnet)
            .collect();
        let mut last = None;
        // A few tries: if several fail, the reason is not the subnet.
        for n in (0..=u8::MAX).filter(|n| !taken.contains(&subnet(*n))).take(8) {
            let created = self
                .docker
                .create_network(CreateNetworkOptions {
                    name: name.to_string(),
                    check_duplicate: true,
                    ipam: Ipam {
                        config: Some(vec![IpamConfig {
                            subnet: Some(subnet(n)),
                            ..Default::default()
                        }]),
                        ..Default::default()
                    },
                    ..Default::default()
                })
                .await;
            match created {
                Ok(_) => return Ok(()),
                // Something outside Docker may overlap this one: try the next.
                Err(e) => last = Some(e),
            }
        }
        Err(last.unwrap_or(Error::DockerResponseServerError {
            status_code: 500,
            message: "no quedan subredes libres para proyectos".into(),
        }))
    }

    async fn networks_of_container(&self, container: &str) -> Result<Vec<String>, Error> {
        let info = self.docker.inspect_container(container, None).await?;
        Ok(info
            .network_settings
            .and_then(|s| s.networks)
            .map(|n| n.into_keys().collect())
            .unwrap_or_default())
    }

    async fn connect_proxy(&self, network: &str) -> Result<(), Error> {
        let Some(proxy) = &self.config.proxy_container else {
            return Ok(());
        };
        if self.networks_of_container(proxy).await?.iter().any(|n| n == network) {
            return Ok(());
        }
        self.docker
            .connect_network(
                network,
                ConnectNetworkOptions {
                    container: proxy.clone(),
                    endpoint_config: EndpointSettings::default(),
                },
            )
            .await
    }

    /// Joins the proxy to every project network again: recreating it loses them.
    pub async fn reconnect_proxy(&self) -> Result<(), Error> {
        if !self.isolates() {
            return Ok(());
        }
        let all = self.docker.list_networks(None::<ListNetworksOptions<String>>).await?;
        for name in all.into_iter().filter_map(|n| n.name).filter(|n| n.starts_with(PREFIX)) {
            self.connect_proxy(&name).await?;
        }
        Ok(())
    }

    /// The Postgres image an environment's database runs on, so that the tools that dump or restore it
    /// are the same major version as its server. The default image when the container cannot be read.
    pub async fn postgres_image_of(&self, name: &str) -> String {
        match self.docker.inspect_container(&db_name(name), None).await {
            Ok(c) => c
                .config
                .and_then(|c| c.image)
                .unwrap_or_else(|| self.config.postgres_image.clone()),
            Err(_) => self.config.postgres_image.clone(),
        }
    }

    /// Where an environment's containers talk to each other: where its database is.
    pub async fn network_of(&self, name: &str) -> Result<String, Error> {
        if !self.isolates() {
            self.ensure_network().await?;
            return Ok(self.config.docker_network.clone());
        }
        let found = self.networks_of_container(&db_name(name)).await?;
        Ok(found
            .iter()
            .find(|n| n.starts_with(PREFIX))
            .or_else(|| found.first())
            .cloned()
            .unwrap_or_else(|| self.config.docker_network.clone()))
    }

    /// Moves the database of an environment made by an earlier version to its project's network.
    /// True when its Odoo container still has to be made again to follow it.
    pub async fn join_project_network(&self, name: &str, project: Uuid) -> Result<bool, Error> {
        if !self.isolates() {
            return Ok(false);
        }
        let target = project_network(project);
        let app = match self.docker.inspect_container(&odoo_name(name), None).await {
            Ok(c) => c,
            Err(e) if not_found(&e) => return Ok(false),
            Err(e) => return Err(e),
        };
        let routed = app.config.and_then(|c| c.labels?.remove("traefik.docker.network"));
        let db = db_name(name);
        let current = self.networks_of_container(&db).await?;
        if current == [target.clone()] && routed.as_deref() == Some(target.as_str()) {
            return Ok(false);
        }
        self.ensure_project_network(project).await?;
        if !current.contains(&target) {
            self.docker
                .connect_network(
                    &target,
                    ConnectNetworkOptions {
                        container: db.clone(),
                        endpoint_config: EndpointSettings::default(),
                    },
                )
                .await?;
        }
        for other in current.into_iter().filter(|n| *n != target) {
            self.docker
                .disconnect_network(
                    &other,
                    DisconnectNetworkOptions {
                        container: db.clone(),
                        force: false,
                    },
                )
                .await?;
        }
        Ok(true)
    }

    pub async fn remove_project_network(&self, project: Uuid) {
        let Some(proxy) = &self.config.proxy_container else {
            return;
        };
        let name = project_network(project);
        self.docker
            .disconnect_network(
                &name,
                DisconnectNetworkOptions {
                    container: proxy.clone(),
                    force: true,
                },
            )
            .await
            .ok();
        if let Err(e) = self.docker.remove_network(&name).await {
            if !not_found(&e) {
                log::warn!("no se pudo eliminar la red {name}: {e}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_project_gets_its_own_network_name() {
        let a = Uuid::from_u128(0x1234_5678_9abc_def0_1234_5678_9abc_def0);
        assert_eq!(project_network(a), "oc-p-123456789abc");
        assert_ne!(project_network(a), project_network(Uuid::new_v4()));
        assert_eq!(subnet(7), "10.201.7.0/24");
    }
}
