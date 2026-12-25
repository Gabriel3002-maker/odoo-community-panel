# Contribuir

Gracias por querer ayudar. El proyecto es de codigo abierto (Apache-2.0) y **los cambios entran solo por pull request, aprobados por el mantenedor**.

## Como proponer un cambio

1. Haz un *fork* y crea una rama desde `main`.
2. Cambia lo minimo necesario y agrega o ajusta pruebas.
3. Antes de abrir el pull request, ejecuta lo mismo que la integracion continua:
   - `cargo fmt --all -- --check`
   - `cargo clippy --workspace --all-targets -- -D warnings`
   - `cargo test --workspace`
   - en `frontend/`: `npm ci` y `npm run build`
4. Abre el pull request explicando que cambia y por que, y como lo probaste.

`main` esta protegida: nada entra sin revision y sin la integracion continua en verde. El mantenedor puede pedir cambios o rechazar una propuesta; no es algo personal.

## Licencia de tus aportes

Al enviar un aporte aceptas que se publica bajo la licencia del proyecto (Apache-2.0), como indica su seccion 5.

## Seguridad

No abras un issue publico con los detalles de una vulnerabilidad. Mira [SECURITY.md](SECURITY.md).

## Estilo

Los textos que ve el usuario en el panel van en espanol, sin acentos (como el resto de la interfaz). El codigo y sus comentarios, en ingles.