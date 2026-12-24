# Installed by the panel in every environment (server-wide module odoo_panel_connect).
# Opens an admin session for a link signed by the panel: valid for a minute, usable once.
import hashlib
import hmac
import os
import time

from odoo import SUPERUSER_ID, http
from odoo.http import request

try:
    from odoo.http import db_list  # Odoo 16 to 19
except ImportError:
    from odoo.http.router import db_list  # Odoo 20 moved it out of the package's namespace

_used = {}


class OdooPanelConnect(http.Controller):

    @http.route('/odoo_panel/connect', type='http', auth='none', save_session=True, readonly=False)
    def connect(self, exp='', nonce='', sig='', **kw):
        secret = os.environ.get('PANEL_SECRET', '')
        expected = hmac.new(secret.encode(), f'{exp}.{nonce}'.encode(), hashlib.sha256).hexdigest()
        now = time.time()
        if not secret or not hmac.compare_digest(expected, sig) or not exp.isdigit() or int(exp) < now:
            return request.make_response('Enlace no valido o caducado. Vuelve a pulsar CONNECT.', status=403)

        dbs = db_list(force=True)
        if not dbs:
            return request.redirect('/web/database/selector')
        if request.db != dbs[0]:
            # First hop: bind the session to the database, then come back.
            request.session.db = dbs[0]
            return request.redirect(request.httprequest.full_path)

        for key, until in list(_used.items()):
            if until < now:
                del _used[key]
        if nonce in _used:
            return request.make_response('Este enlace ya se uso. Vuelve a pulsar CONNECT.', status=403)
        _used[nonce] = int(exp)

        user = request.env(user=SUPERUSER_ID).ref('base.user_admin')
        env = request.env(user=user.id)
        request.session.should_rotate = True
        request.session.update({
            'db': dbs[0],
            'login': user.login,
            'uid': user.id,
            'context': dict(env['res.users'].context_get()),
            'session_token': env.user._compute_session_token(request.session.sid),
        })
        return request.redirect('/web')
