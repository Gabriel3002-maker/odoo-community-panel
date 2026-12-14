import { api } from "./api";

/** Opens the environment's Odoo already logged in. */
export async function openConnect(envId: string, onError: (err: unknown) => void) {
  // Opened before the request so the browser does not block it as a popup.
  const tab = window.open("", "_blank");
  try {
    const { url } = await api.connect(envId);
    if (tab) {
      tab.opener = null;
      tab.location.href = url;
    } else window.location.href = url;
  } catch (err) {
    tab?.close();
    onError(err);
  }
}
