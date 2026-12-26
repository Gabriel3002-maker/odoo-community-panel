# Seguridad

El panel controla Docker en tu servidor y guarda credenciales. Tratalo como una herramienta de administracion, no como un servicio publico. Este documento dice que protege y que no.

## Que protege

- **Cuentas:** las contrasenas se guardan con hash. El registro queda cerrado al instalar; las cuentas nuevas entran por invitacion de un solo uso (solo se guarda el hash del enlace, caduca a los 7 dias). Desactivar una cuenta o quitar a alguien de un proyecto surte efecto en la siguiente peticion.
- **Roles por proyecto:** lider, desarrollador y consultor. Todas las rutas pasan por un unico control de acceso. Un usuario ajeno al proyecto recibe 404, como si no existiera. Un desarrollador no toca produccion ni la configuracion del proyecto; un consultor no tiene consola, editor ni commits.
- **Redes:** cada proyecto tiene su propia red de Docker, y con ufw los entornos solo llegan al servidor por los puertos 80 y 443 (no por SSH). Un entorno no ve las bases ni el Odoo de otro proyecto. Los entornos de un mismo proyecto comparten red.
- **Contenedores de Odoo:** corren como el usuario `odoo`, sin privilegios, sin `docker.sock` y con limites de memoria, CPU y numero de procesos (una bomba de procesos dentro de un entorno no llena el servidor). Los contenedores nuevos llevan ademas `no-new-privileges`; los que ya existian lo reciben cuando el panel los recrea.
- **Webhooks de GitHub:** se aceptan solo con la firma HMAC correcta.
- **Borrados:** eliminar un proyecto o un entorno pide escribir su nombre exacto en el panel.
- **Panel:** HTTPS con certificado valido y cabecera HSTS en el sitio del panel.
- **Sesiones y claves:** cambiar o restablecer la contrasena cierra las demas sesiones de esa cuenta. Cambiar la clave SSH de un entorno corta las conexiones SSH que seguian abiertas con la clave anterior (en unos 20 segundos). La puerta SSH acepta como maximo 200 conexiones a la vez y 20 por direccion, y cierra la que no termina de autenticarse en 2 minutos, para que una inundacion de conexiones inactivas no agote los descriptores del proceso del panel.
- **Tokens de GitHub:** los comandos de git del panel no confian en la configuracion del checkout (`.git/config`), que un desarrollador puede editar: parten de una propia, de modo que el token no puede enviarse a otro servidor ni a un comando elegido por el.

## Que NO protege (limites conocidos)

- **Secretos en claro en la base del panel:** tokens de GitHub de los repositorios, secretos de webhook, la contrasena del SMTP y las contrasenas de la base de datos y del administrador de cada Odoo. Quien lea la base del panel (o una copia suya) los obtiene. Hay que proteger la base y sus copias, y usar tokens de GitHub con el menor permiso posible (de un solo repositorio, solo lectura si no necesitas commits).
- **Puerta SSH dentro del proceso del panel:** el servidor SSH de los entornos (puerto 2222) corre en el mismo proceso que el panel, que tiene acceso a Docker. Un fallo en ese codigo, antes de autenticar, afectaria al panel. Si no la usas, apagala con `SSH_PORT=0`. Cuando se usa: una sola clave por entorno (no distingue personas; cambiala si alguien se va) y lista de IP permitidas, que empieza vacia.
- **Quien desarrolla ejecuta codigo en tu servidor:** un desarrollador puede ejecutar lo que quiera dentro de los contenedores de su proyecto. Los limites de arriba reducen el alcance, pero no equivalen a un aislamiento de maquina virtual. No des acceso de desarrollador a quien no sea de confianza.
- **Datos reales en staging:** el staging es una copia de produccion (neutralizada: sin correos ni cron). Quien entre a staging ve datos reales de produccion.
- **Confirmaciones solo en la pantalla:** pedir el nombre antes de borrar es de la interfaz; la API acepta el borrado de quien tenga permiso.
- **Sesiones:** el token de sesion se guarda en el navegador (`localStorage`) y dura 24 horas, asi que una falla XSS en el panel lo robaria. La pagina envia una politica de contenido (CSP) en modo "solo informar" mientras se comprueba que no rompe el editor ni la terminal; aun no bloquea nada.
- **Sin auditoria externa:** el codigo no ha sido revisado por terceros.

## Recomendaciones para el servidor

- Cierra el acceso de `root` por contrasena en SSH y usa claves; activa `fail2ban`.
- No publiques en internet los puertos de otros servicios del mismo servidor (Docker se salta ufw al publicar puertos).
- Guarda respaldos fuera del servidor (hay copia a la nube en Ajustes) y prueba una restauracion.
- Rota los logs de Docker (`log-opts` con `max-size`) y vigila el disco: con menos de 4 GB libres el instalador se niega a actualizar.
- Aplica las actualizaciones de seguridad del sistema operativo.

## Reportar un problema

Escribe al titular del repositorio de forma privada (no abras un issue publico con los detalles de una vulnerabilidad). Indica la version, que pasa y como reproducirlo.
