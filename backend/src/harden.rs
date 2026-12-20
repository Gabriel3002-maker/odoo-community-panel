//! When the panel starts, environments made by an earlier version get the memory and CPU limits,
//! have Odoo's database manager closed and move to their project's network. Afterwards the proxy is
//! kept joined to those networks.

use crate::{handlers::instances::panel_secret, models::instance, AppState};
use sea_orm::EntityTrait;
use std::time::Duration;

const RECONNECT_EVERY: Duration = Duration::from_secs(20);

pub async fn run(s: AppState) {
    // First, so that environments already moved are reachable again right away.
    reconnect(&s).await;
    upgrade_environments(&s).await;
    loop {
        tokio::time::sleep(RECONNECT_EVERY).await;
        reconnect(&s).await;
    }
}

async fn reconnect(s: &AppState) {
    if let Err(e) = s.orchestrator.reconnect_proxy().await {
        log::warn!("no se pudo conectar el proxy a las redes de los proyectos: {e}");
    }
}

async fn upgrade_environments(s: &AppState) {
    let envs = match instance::Entity::find().all(&s.db).await {
        Ok(envs) => envs,
        Err(e) => {
            log::warn!("no se pudieron revisar los entornos: {e}");
            return;
        }
    };
    for env in envs {
        if env.status == "provisioning" {
            continue;
        }
        let lock = s.instance_lock(env.id);
        let _guard = lock.lock().await;
        let moved = match s.orchestrator.join_project_network(&env.name, env.project_id).await {
            Ok(moved) => moved,
            Err(e) => {
                log::warn!("{}: no se pudo pasar a la red de su proyecto: {e}", env.name);
                false
            }
        };
        let open = s.orchestrator.open_db_manager(&env.name).await;
        let running = match open {
            Some(running) => Some(running),
            None if moved => Some(s.orchestrator.status(&env.name).await != "exited"),
            None => None,
        };
        if let Some(running) = running {
            let secret = panel_secret(s, env.id);
            let done = s
                .orchestrator
                .recreate_odoo(
                    &env.name,
                    &env.odoo_version,
                    &env.db_password,
                    &env.admin_password,
                    &secret,
                    running,
                )
                .await;
            match done {
                Ok(()) => log::info!("{}: contenedor de Odoo actualizado", env.name),
                Err(e) => log::warn!("{}: no se pudo actualizar el contenedor de Odoo: {e}", env.name),
            }
        }
        if let Err(e) = s.orchestrator.apply_limits(&env.name).await {
            log::warn!("{}: no se pudieron poner los limites: {e}", env.name);
        }
    }
}
