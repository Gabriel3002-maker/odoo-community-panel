# Odoo Community Panel

Panel al estilo de odoo.sh para **Odoo Community**, instalado en tu propio servidor. Backend en Rust (Axum), panel en React y una instancia de Odoo con su PostgreSQL en Docker por cada entorno.

> **Estado: beta.** Funciona y esta en uso en un servidor real, pero ha tenido poca prueba externa. Lee antes [Seguridad](SECURITY.md): hay limites que debes conocer, sobre todo si das acceso a otras personas. No lo ofrezcas a terceros que no conozcas.

## Que hace

- **Proyectos y entornos:** produccion, staging (copia neutralizada de produccion) y desarrollo. Odoo 16, 17, 18, 19 y 20 Community.
- **Repositorios de GitHub:** cada commit se construye en una base desechable y se despliega si pasa, o actualiza directamente la base (modo rapido). Cada repositorio puede indicar la carpeta donde estan sus modulos (por ejemplo `apps/odoo/addons`); vacio, los busca por todo el repo. El boton **Probar** comprueba la lectura, la rama, el permiso de escritura y el ultimo aviso del webhook.
- **Flujo con ramas:** crea ramas y entornos de desarrollo desde el panel y fusiona hacia staging o produccion con la API de GitHub.
- **Equipos y roles:** lider, desarrollador y consultor por proyecto, con invitaciones por enlace de un solo uso (tambien por correo y en lote). Los consultores usan Odoo y los respaldos, pero no desarrollan.
- **Redes aisladas:** cada proyecto tiene su propia red de Docker; un entorno no ve los de otros proyectos ni el SSH del servidor.
- **Trabajo en el entorno:** consola web, editor de codigo con commit y push, monitor de recursos, historial con el motivo de cada fallo y logs descargables.
- **Acceso SSH por entorno:** una clave por entorno y una lista de direcciones IP permitidas; entras al contenedor (terminal, `sftp`), no al servidor.
- **Respaldos:** manuales y diarios, restauracion, copia opcional a la nube y prueba de migracion a la version siguiente con OpenUpgrade.
- **Correo SMTP** (uno para todo el panel): invitaciones, recuperar contrasena y aviso de builds, despliegues y respaldos fallidos.
- **Actividad:** quien desplego, fusiono, respaldo, abrio una terminal o creo y borro entornos.

Mas detalle en la [guia de uso](docs/guia.md).

## Instalar en un servidor

En un servidor Linux (Docker se instala solo si falta) y dos registros DNS hacia su IP (`panel.midominio.com` y `*.odoo.midominio.com`), o un token de Cloudflare para que el instalador los cree:

```bash
curl -fsSL https://github.com/Gabriel3002-maker/odoo-community-panel/releases/latest/download/install.sh | sudo sh
```

> Ese comando funciona cuando exista una version publicada (una etiqueta `v*`, que lanza `.github/workflows/release.yml`). Mientras no la haya, compila el instalador desde `installer/`.

Sin opciones abre un **asistente web** temporal (puerto 8765): pones el dominio y el correo, revisa el servidor y ves la instalacion en directo. La direccion lleva una clave secreta y va por HTTP, asi que no se piden claves en ella; la contrasena del administrador solo se muestra en la terminal. Con `--local` solo escucha en 127.0.0.1 (para un tunel SSH). Se cierra solo al terminar.

Sin asistente: `... | sudo sh -s -- --dominio midominio.com --email tu@correo.com`.

El instalador (un solo binario hecho en Rust, en `installer/`) revisa el servidor, genera las claves, levanta el panel y crea tu usuario.

- Sin Docker: lo instala con el script oficial (`get.docker.com`) antes de seguir; la revision lo avisa y `--simular` no cambia nada.
- Servidor limpio (sin nginx): usa Traefik en los puertos 80 y 443 con certificados de Let's Encrypt; no hace falta instalar nginx.
- Servidor con nginx: anade un sitio nuevo sin tocar los demas; necesita un certificado para `panel.midominio.com` y `*.odoo.midominio.com` (`--cert`), o con `--cloudflare` (token en `CLOUDFLARE_API_TOKEN`) el instalador crea el DNS y el certificado y programa su renovacion.
- Con ufw activo, anade reglas para que los entornos solo lleguen al servidor por los puertos 80 y 443, y abre el puerto SSH de los entornos (2222).
- `--simular` dice que haria sin cambiar nada; ademas hay `actualizar`, `desinstalar` y `crear-usuario`. `odoo-panel-install --ayuda` lista las opciones.
- `actualizar` no hace copias por ti: antes guarda `.env`, `docker-compose.yml` y un volcado de la base del panel. Pide al menos 4 GB libres en el disco de Docker y recrea los contenedores de Odoo de los entornos (un corte de unos segundos cada uno).

## Configuracion

Variables de entorno del backend (en `.env`):

| Variable | Para que sirve |
|---|---|
| `JWT_SECRET` | Firma las sesiones. El instalador genera uno; en desarrollo pon uno propio y largo. |
| `DATABASE_URL` | Base de datos del panel. |
| `BASE_DOMAIN`, `PUBLIC_SCHEME`, `PUBLIC_URL` | Dominio de los entornos y direccion publica del panel (para los enlaces de los correos). |
| `ALLOW_REGISTRATION` | Registro abierto. El instalador lo cierra. |
| `ODOO_IMAGE`, `POSTGRES_IMAGE`, `POSTGRES_IMAGE_20` | Imagenes. Odoo 20 necesita PostgreSQL 16 o mas (`postgres:16-alpine` por defecto). |
| `PROXY_CONTAINER`, `DOCKER_NETWORK` | Proxy (Traefik) al que se conectan las redes de los proyectos. |
| `ODOO_MEMORY_MB`, `DB_MEMORY_MB`, `ODOO_CPUS` | Limites de cada entorno. |
| `IDLE_STOP_HOURS` | Horas sin uso para apagar solos los entornos de staging y desarrollo (6 por defecto; produccion nunca). Se ajusta por entorno. |
| `SSH_PORT`, `SSH_HOST` | Puerta SSH de los entornos. `SSH_PORT=0` la apaga. |

## Requisitos para desarrollar

- Rust (edicion 2021)
- Docker y Docker Compose
- Node 22

## Arranque en desarrollo

```bash
cp .env.example .env          # cambia JWT_SECRET antes de arrancar
docker compose up -d          # PostgreSQL del panel y Traefik
cargo run -p odoo-community-backend
```

En otra terminal:

```bash
cd frontend
npm install
npm run dev
```

El panel queda en `http://localhost:5173` y cada entorno en `http://<nombre>.localhost`, segun `BASE_DOMAIN`.

**Importante:** `JWT_SECRET` tiene un valor por defecto que es publico. Pon uno propio, largo y aleatorio.

Antes de subir cambios: `cargo fmt --check`, `cargo clippy --workspace -- -D warnings`, `cargo test --workspace` y, en `frontend/`, `npm run build`. La integracion continua (`.github/workflows/ci.yml`) hace lo mismo.

## Estructura

- `backend/` API, orquestacion de Docker, builds, despliegues, respaldos, equipos y la puerta SSH
- `frontend/` panel web
- `installer/` instalador en Rust (asistente web, nginx o Traefik, certificados)
- `deploy/` Dockerfiles y script de instalacion

## Licencia

[Apache-2.0](LICENSE): puedes usarlo, modificarlo y distribuirlo, tambien en tu empresa, conservando el aviso de autoria (ver [NOTICE](NOTICE)). Se entrega tal cual, sin garantia.

El proyecto lo mantiene una sola persona: los cambios entran por pull request y los aprueba el mantenedor; ver [CONTRIBUTING.md](CONTRIBUTING.md). Si tu empresa lo usa y necesita instalacion, soporte, migraciones o modulos a medida, abre una conversacion en la pagina del proyecto.

El modulo `odoo_panel_connect`, que el panel instala dentro de Odoo, es LGPL-3.0. Odoo es una marca de Odoo S.A.; este proyecto no es un producto oficial de Odoo.