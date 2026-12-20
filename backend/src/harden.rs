//! Once, when the panel starts: environments made by an earlier version get the memory and CPU
//! limits and have Odoo's database manager closed.

use crate::{handlers::instances::panel_secret, models::instance, AppState};
use sea_orm::EntityTrait;

pub async fn run(s: AppState) {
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
        if let Some(running) = s.orchestrator.open_db_manager(&env.name).await {
            let secret = panel_secret(&s, env.id);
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
                Ok(()) => log::info!("{}: gestor de bases cerrado", env.name),
                Err(e) => log::warn!("{}: no se pudo cerrar el gestor de bases: {e}", env.name),
            }
        }
        if let Err(e) = s.orchestrator.apply_limits(&env.name).await {
            log::warn!("{}: no se pudieron poner los limites: {e}", env.name);
        }
    }
}
