(() => {
  'use strict';
  const STORAGE_KEY = 'rudelguck-playlist-visible-v1';
  const PLAYLIST_CLASS = 'is-playlist-open';
  let wasOpen = false;
  try { wasOpen = localStorage.getItem(STORAGE_KEY) === '1'; } catch (_) {}

  function init() {
    const app = document.querySelector('.rudelguck-app');
    if (app?.classList.contains('player-popup')) return true;
    const workspace = app?.querySelector('.workspace');
    const player = workspace?.querySelector('.player-column');
    const playlist = workspace?.querySelector('.playlist');
    const toolbar = app?.querySelector('.room-header-actions');
    if (!app || !workspace || !player || !playlist || !toolbar) return false;
    if (toolbar.querySelector('.floating-playlist-toggle')) return true;
    const members = app.querySelector('.members-toggle');
    const people = workspace.querySelector('.users-pane');
    const overlay = app.querySelector('.playlist-manager-overlay');
    const manager = overlay?.querySelector('.playlist-manager');
    const closeSettings = manager?.querySelector('.settings-close-button');
    if (!members || !people || !closeSettings) return false;
    const membersOpen = () => members.getAttribute('aria-expanded') === 'true';

    const button = document.createElement('button');
    button.type = 'button';
    button.className = 'floating-playlist-toggle';
    button.setAttribute('aria-label', 'Toggle playlist');
    button.setAttribute('title', 'Playlist');
    button.setAttribute('aria-controls', 'floating-playlist');
    button.innerHTML = '<svg viewBox="0 0 24 24" aria-hidden="true"><path d="M8 6h13M8 12h13M8 18h13"/><path d="M3 6h.01M3 12h.01M3 18h.01"/></svg>';
    playlist.id = 'floating-playlist';
    toolbar.prepend(button);

    const setOpen = (open) => {
      app.classList.toggle(PLAYLIST_CLASS, open);
      button.setAttribute('aria-expanded', String(open));
      button.setAttribute('aria-pressed', String(open));
      try { localStorage.setItem(STORAGE_KEY, open ? '1' : '0'); } catch (_) {}
    };
    setOpen(wasOpen);
    button.addEventListener('click', (event) => {
      event.stopPropagation();
      setOpen(!app.classList.contains(PLAYLIST_CLASS));
    });

    const dismiss = (target) => {
      if (app.classList.contains(PLAYLIST_CLASS) && !playlist.contains(target) && !button.contains(target)) {
        setOpen(false);
      }
      if (membersOpen() && !members.contains(target) && !people.contains(target)) members.click();
      for (const details of document.querySelectorAll('details[open]')) {
        if (!details.contains(target)) details.open = false;
      }
      if (overlay.open && !manager.contains(target)) closeSettings.click();
    };

    document.addEventListener('pointerdown', (event) => {
      const target = event.target;
      if (!(target instanceof Node)) return;
      dismiss(target);
    });
    document.addEventListener('keydown', (event) => {
      if (overlay.open && event.key === 'Tab' && !event.defaultPrevented) {
        const controls = Array.from(manager.querySelectorAll('button, input, select, textarea, a[href], summary, [tabindex]'))
          .filter(control => control.tabIndex >= 0 && !control.matches(':disabled') && control.getClientRects().length > 0);
        const first = controls[0];
        const last = controls[controls.length - 1];
        const from = event.shiftKey ? first : last;
        if (from && from === document.activeElement) {
          event.preventDefault();
          (event.shiftKey ? last : first).focus();
        }
        return;
      }
      if (event.key !== 'Escape' || event.defaultPrevented) return;
      if (overlay.open) return;
      if (app.classList.contains(PLAYLIST_CLASS)) { setOpen(false); event.preventDefault(); return; }
      if (membersOpen()) { members.click(); event.preventDefault(); return; }
      const openDetail = app.querySelector('details[open]');
      if (openDetail) { openDetail.open = false; event.preventDefault(); }
    });
    return true;
  }

  if (!init()) {
    const observer = new MutationObserver(() => { if (init()) observer.disconnect(); });
    observer.observe(document.documentElement, {childList: true, subtree: true});
    document.addEventListener('DOMContentLoaded', () => { if (init()) observer.disconnect(); }, {once: true});
  }
})();
