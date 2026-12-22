# Odoo Community Panel

Panel al estilo de odoo.sh para **Odoo Community**, instalado en tu propio servidor. Backend en Rust (Axum), panel en React y una instancia de Odoo con su PostgreSQL en Docker por cada entorno.

> **En desarrollo.** Pensado para un solo administrador: el registro de usuarios se cierra al instalar. Todavia falta aislar la red entre entornos y encriptar las claves guardadas; no se lo des a terceros.

## Que hace

- Proyectos con entornos de produccion, staging (copia neutralizada de produccion) y desarrollo. Odoo 16, 17, 18, 19 y 20.
- Repositorios de GitHub: cada commit se construye en una base desechable y se despliega si pasa, o actualiza directamente la base (modo rapido).
- Historial con el motivo de cada fallo y logs descargables.
- Consola, editor de codigo con commit y push, monitor de recursos.
- Respaldos manuales y diarios, restauracion y prueba de migracion a la version siguiente con OpenUpgrade.

## Instalar en un servidor

En un servidor Linux (Docker se instala solo si falta) y dos registros DNS hacia su IP (`panel.midominio.com` y `*.odoo.midominio.com`), o un token de Cloudflare para que el instalador los cree:

```bash
curl -fsSL https://github.com/Gabriel3002-maker/odoo-community-panel/releases/latest/download/install.sh | sudo sh
```

Sin opciones abre un **asistente web** temporal (puerto 8765): pones el dominio y el correo, revisa el servidor y ves la instalacion en directo. La direccion lleva una clave secreta y va por HTTP, asi que no se piden claves en ella; la contrasena del administrador solo se muestra en la terminal. Con `--local` solo escucha en 127.0.0.1 (para un tunel SSH). Se cierra solo al terminar.

Sin asistente: `... | sudo sh -s -- --dominio midominio.com --email tu@correo.com`.

El instalador (un solo binario hecho en Rust, en `installer/`) revisa el servidor, genera las claves, levanta el panel y crea tu usuario.

- Sin Docker: lo instala con el script oficial (`get.docker.com`) antes de seguir; la revision lo avisa y `--simular` no cambia nada.
- Servidor limpio (sin nginx): usa Traefik en los puertos 80 y 443 con certificados de Let's Encrypt; no hace falta instalar nginx.
- Servidor con nginx: anade un sitio nuevo sin tocar los demas; necesita un certificado para `panel.midominio.com` y `*.odoo.midominio.com` (`--cert`), o con `--cloudflare` (token en `CLOUDFLARE_API_TOKEN`) el instalador crea el DNS y el certificado y programa su renovacion.
- `--simular` dice que haria sin cambiar nada; ademas hay `actualizar`, `desinstalar` y `crear-usuario`. `odoo-panel-install --ayuda` lista las opciones.

Las imagenes y el instalador los publica `.github/workflows/release.yml` al subir una etiqueta `v*`.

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

## Estructura

- `backend/` API, orquestacion de Docker, builds, despliegues y respaldos
- `frontend/` panel web

## Licencia

Todos los derechos reservados. El codigo se publica para que pueda verse; ver [LICENSE](LICENSE).
