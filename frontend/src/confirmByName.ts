/**
 * Asks for the exact name before something that cannot be undone, like GitHub does. True only when it
 * was typed right; a wrong name or cancelling does nothing.
 */
export function confirmByName(what: string, name: string): boolean {
  const typed = window.prompt(`${what}\n\nEsto no se puede deshacer. Escribe "${name}" para confirmar:`);
  if (typed === null) return false;
  if (typed.trim() !== name) {
    window.alert("El nombre no coincide: no se elimino nada.");
    return false;
  }
  return true;
}
