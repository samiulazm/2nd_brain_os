/**
 * Prodigy Brain — open / close surface for the trust page ("What the
 * agents did"). Same event-based model as `useHomeView`: this owns no
 * state; App.vue listens and swaps `TrustView` in for the editor.
 *
 * Events:
 *   - `solomd:open-trust`  → show the page
 *   - `solomd:close-trust` → back to where the user was
 */

export const TRUST_OPEN_EVENT = 'solomd:open-trust';
export const TRUST_CLOSE_EVENT = 'solomd:close-trust';

export function useTrustView() {
  function openTrust() {
    window.dispatchEvent(new CustomEvent(TRUST_OPEN_EVENT));
  }
  function closeTrust() {
    window.dispatchEvent(new CustomEvent(TRUST_CLOSE_EVENT));
  }
  return { openTrust, closeTrust };
}
