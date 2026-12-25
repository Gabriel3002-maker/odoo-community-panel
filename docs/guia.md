# Guia de uso

Pasos habituales, de punta a punta. Los nombres entre comillas son los de la pantalla.

## 1. Crear un proyecto

En "Proyectos", crea uno con nombre y version de Odoo (16 a 20). Se crea su red aislada y su entorno de produccion. Odoo 20 usa PostgreSQL 16.

## 2. Enlazar un repositorio

Proyecto, "Ajustes", "Repositorios de GitHub", "Anadir repositorio":

- **URL** del repositorio, por ejemplo `https://github.com/usuario/repo`.
- **Rama por defecto**, normalmente `main`.
- **Token:** obligatorio si el repositorio es privado. Crea un token de GitHub de un solo repositorio con **Contents: Read-only** para construir y desplegar, o **Read and write** si tambien quieres commits, ramas y fusiones desde el panel.
- **Carpeta de modulos (opcional):** donde estan los modulos dentro del repo, por ejemplo `apps/odoo/addons`. Vacio, el panel busca modulos (`__manifest__.py`) por todo el repositorio. Ponla si el repo es un monorepo o tiene otras carpetas con manifiestos que no son modulos tuyos. Se aplica en el siguiente despliegue.
- **Ejecutar tests** en cada build (mas lento).

El boton **Probar** de cada repositorio comprueba si el token lee, si la rama existe, si puede escribir y cuando fue el ultimo aviso del webhook.

### Webhook

En el repositorio de GitHub: Settings, Webhooks, Add webhook. Usa la "Payload URL" y el "Secret" que muestra el panel (en el desplegable del repositorio), tipo `application/json` y el evento `push`. Cada push construye la rama; si hay un entorno con esa rama y el build pasa, se despliega.

## 3. Ramas y entornos

Cada entorno sigue la rama que lleva su nombre. Si un repositorio no tiene esa rama, usa su rama por defecto; si la rama no existe en ningun repositorio, el entorno conserva su codigo y la pantalla lo avisa.

- **Crear un entorno de desarrollo** con rama nueva: el panel crea la rama en GitHub y el entorno.
- **Fusionar** hacia staging o produccion desde el historial. En produccion solo el lider. Los conflictos se resuelven con git en tu equipo.
- Recomendacion: protege `main` tambien en GitHub.

## 4. Builds y despliegues

Cada commit se construye en una base desechable: se instalan todos los modulos del repositorio y, si pasa, se despliega. En el historial ves el motivo de cada fallo y puedes descargar los logs. El historial tiene pestanas (Todo, Builds, Despliegues, Respaldos) y busqueda por commit o autor.

## 5. Equipo

Proyecto, "Equipo":

| Rol | Puede |
|---|---|
| Lider | Todo en su proyecto, incluida produccion, repositorios y equipo. |
| Desarrollador | Ver logs e historial, crear entornos de desarrollo, consola, editor y commits en desarrollo y staging. No toca produccion ni ajustes. |
| Consultor | Abrir Odoo (con su propio usuario de Odoo) en staging y produccion y manejar respaldos. Sin consola, editor ni commits. |

Invita con un enlace de un solo uso (caduca a los 7 dias) o, con el SMTP configurado, por correo y en lote. El enlace se muestra una sola vez.

## 6. Correo (SMTP)

En la pagina de Proyectos, "Correo del panel (SMTP)": servidor, puerto, usuario, contrasena y remitente, y "Enviar prueba". Sirve para las invitaciones, recuperar contrasena y avisar a los lideres cuando falla un build, un despliegue o un respaldo (como maximo un aviso por tipo y entorno por hora).

## 7. Acceso SSH a un contenedor

Pestana "SSH" del entorno (en produccion solo el lider):

1. Escribe tus direcciones IP permitidas y guarda (sin ellas nadie entra).
2. "Crear la clave" y guarda la privada: solo se muestra una vez. En Linux y macOS, `chmod 600` al archivo; en Windows, quita los permisos heredados con `icacls`.
3. Conecta: `ssh -i clave -p 2222 NOMBRE_DEL_ENTORNO@host-del-panel`.
4. Copia archivos con `sftp` (o `scp -s`).

Entras al contenedor del entorno como el usuario `odoo`, nunca al servidor. La clave es unica por entorno: cambiala si alguien deja el equipo. Se registra cada conexion en "Actividad".

## 8. Respaldos y migracion

Respaldos manuales y diarios, con restauracion y copia opcional a la nube. La pestana "Upgrade" prueba la migracion a la version siguiente con OpenUpgrade en una copia, sin tocar la base real. Hoy esa prueba solo detecta tus modulos hasta dos niveles de carpeta.

## 9. Problemas frecuentes

- **Odoo no ve mis modulos:** revisa la "carpeta de modulos" del repositorio y haz un despliegue; en Odoo, activa el modo desarrollador y pulsa "Actualizar lista de aplicaciones".
- **"NO_MODULES" en el build:** la carpeta indicada no existe en esa rama o no tiene ningun `__manifest__.py`.
- **El build falla con `MANIFEST_ERROR`:** un `__manifest__.py` no se puede leer; el mensaje dice cual.
- **El panel se niega a actualizar:** hay menos de 4 GB libres en el disco de Docker.
- **Connect da error:** el modulo de conexion se actualiza al arrancar el panel; un entorno ya en marcha lo recibe cuando el panel recrea su contenedor.
