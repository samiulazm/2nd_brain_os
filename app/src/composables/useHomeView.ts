/**
 * Prodigy Brain — open / close surface for the Home ("Today") screen.
 *
 * Same event-based model as `useInboxView`: this composable owns no state,
 * it dispatches `window` CustomEvents that App.vue listens for and toggles a
 * local boolean to swap `HomeView` in for the editor.
 *
 * Events:
 *   - `solomd:open-home`  → show Home
 *   - `solomd:close-home` → back to the editor
 */

export const HOME_OPEN_EVENT = 'solomd:open-home';
export const HOME_CLOSE_EVENT = 'solomd:close-home';

export function useHomeView() {
  function openHome() {
    window.dispatchEvent(new CustomEvent(HOME_OPEN_EVENT));
  }
  function closeHome() {
    window.dispatchEvent(new CustomEvent(HOME_CLOSE_EVENT));
  }
  return { openHome, closeHome };
}
