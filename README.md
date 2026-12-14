# Odoo Community Panel

Panel al estilo de odoo.sh para **Odoo Community**, instalado en tu propio servidor. Backend en Rust (Axum), panel en React y una instancia de Odoo con su PostgreSQL en Docker por cada entorno.

> **En desarrollo.** Todavia no tiene HTTPS, limite de intentos ni aislamiento de red entre entornos: no lo expongas a internet ni se lo des a terceros.

## Que hace

- Proyectos con entornos de produccion, staging (copia neutralizada de produccion) y desarrollo. Odoo 16, 17, 18 y 19.
- Repositorios de GitHub: cada commit se construye en una base desechable y se despliega si pasa, o actualiza directamente la base (modo rapido).
- Historial con el motivo de cada fallo y logs descargables.
- Consola, editor de codigo con commit y push, monitor de recursos.
- Respaldos manuales y diarios, restauracion y prueba de migracion a la version siguiente con OpenUpgrade.

## Requisitos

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
