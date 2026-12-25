/* The menu that takes over once the top bar has scrolled away. It keeps clear of the Shelf. */
(() => {
  const { root, live } = window.slip, box = document.getElementById('menu'), btn = box.querySelector('button'), list = box.querySelector('nav');
  let from = 0;
  const set = on => { from = scrollY; box.classList.toggle('open', on); list.hidden = !on; btn.setAttribute('aria-expanded', on); btn.setAttribute('aria-label', on ? 'Close menu' : 'Menu'); };
  function place() {
    const e = live.edge, w = root.clientWidth, narrow = w < 1240; box.dataset.at = e === 'bottom' ? 'tr' : e === 'right' && w > 860 ? narrow ? 'bl' : 'tl' : narrow ? 'br' : 'tr';
    const gone = scrollY > innerHeight * .5; box.classList.toggle('in', gone); if (!list.hidden && (!gone || Math.abs(scrollY - from) > 160)) set(false);
  }
  btn.addEventListener('click', () => { place(); set(list.hidden); });
  list.addEventListener('click', e => { if (e.target.closest('a')) set(false); });
  addEventListener('pointerdown', e => { if (!list.hidden && !box.contains(e.target)) set(false); });
  addEventListener('keydown', e => { if (e.key === 'Escape' && !list.hidden) { set(false); btn.focus(); } });
  addEventListener('scroll', place, { passive: true }); addEventListener('resize', place); document.addEventListener('change', () => setTimeout(place, 400)); setTimeout(place, 300);
})();
