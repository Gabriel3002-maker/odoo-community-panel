#!/bin/sh
# Downloads odoo-panel-install, checks it and runs it. Without options it opens the web assistant:
#   curl -fsSL https://github.com/Gabriel3002-maker/odoo-community-panel/releases/latest/download/install.sh | sudo sh
# With options it installs without asking:
#   ... | sudo sh -s -- --dominio midominio.com --email tu@correo.com
set -eu

REPO="Gabriel3002-maker/odoo-community-panel"
FILE="odoo-panel-install-linux-x86_64"
URL="https://github.com/$REPO/releases/latest/download"

[ "$(uname -s)" = Linux ] && [ "$(uname -m)" = x86_64 ] || { echo "Solo Linux x86_64." >&2; exit 1; }
[ "$(id -u)" = 0 ] || { echo "Ejecutalo como root (o con sudo)." >&2; exit 1; }

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
curl -fsSL "$URL/$FILE" -o "$tmp/$FILE"
curl -fsSL "$URL/$FILE.sha256" -o "$tmp/$FILE.sha256"
(cd "$tmp" && sha256sum -c "$FILE.sha256" >/dev/null) || { echo "La descarga no coincide con su suma de control." >&2; exit 1; }

install -m 0755 "$tmp/$FILE" /usr/local/bin/odoo-panel-install
# Without options it opens the web assistant; with options it installs right away.
if [ "$#" -eq 0 ]; then
  exec /usr/local/bin/odoo-panel-install asistente
fi
exec /usr/local/bin/odoo-panel-install instalar "$@"
