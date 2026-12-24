/* Two scenes that play by themselves while they are in view: one Shelf on five devices, and a computer's memory drawn to scale. */
(() => {
  const { root, calm, slip = window.slip } = window.slip, $ = (s, r = document) => r.querySelector(s), $$ = (s, r = document) => [...r.querySelectorAll(s)];
  const seen = (el, f, at = .35) => new IntersectionObserver(([e]) => f(e.isIntersecting), { threshold: at }).observe(el);
  const ease = 'cubic-bezier(.2,.9,.25,1)', use = id => `<svg aria-hidden="true"><use href="#${id}"/></svg>`;

  /* ---------- One Shelf, five devices ---------- */
  const fleet = $('.fleet'), said = $('.said'), devs = {}, foot = (b, type) => `<span class="f"><span class="src">${use('b-' + b)}</span><b>${type}</b><span class="w"> · now</span></span>`;
  const make = h => { const t = document.createElement('template'); t.innerHTML = h; return t.content.firstElementChild; };
  const things = {
    colour: () => { const c = $('#deskShelf .pick').cloneNode(true); return [c, make(`<div class="pc pc-colour pick" style="--c:${slip.pick}"><b class="hex">${slip.pick.toUpperCase()}</b></div>`)]; },
    photo: (src, name) => [make(`<div class="card photo"><img src="img/${src}.webp" alt="">${foot('pic', 'Image')}</div>`), make(`<div class="pc pc-img"><img src="img/${src}.webp" alt=""><b>${name}</b></div>`)],
    text: t => [make(`<div class="card text"><span class="t">${t}</span>${foot('mail', 'Text')}</div>`), make(`<div class="pc pc-txt">${t}</div>`)],
    link: (t, host) => [make(`<div class="card link"><span class="g" style="--gy:17">${use('i-globe')}</span><span class="t">${t}</span>${foot('web', host)}</div>`), make(`<div class="pc pc-link"><span>${use('i-link')}</span><b>${t}</b></div>`)],
  };
  for (const d of $$('.dev', fleet)) {
    const k = d.dataset.dev, ph = $('.phone', d); d._ph = !!ph; devs[k] = d;
    if (ph) { ph.append($('#clipsT').content.cloneNode(true)); d._row = $('.ph-grid', ph); $('.pick', d._row)?.remove(); $$('img', ph).forEach(i => i.loading = 'eager'); }
    else { const s = $('.last .shelf.still').cloneNode(true); s.classList.remove('still'); $('.scr', d).append(s); d._row = $('.sh-cards', s); $('.pick', d._row)?.remove(); $$('.w', s).forEach((w, i) => w.textContent = ' · ' + [4, 9, 16, 22, 31, 44, 52, 58][i % 8] + 'm'); while (d._row.children.length > 6) d._row.lastElementChild.remove(); }
  }
  function put(d, node, first) {
    const row = d._row, kids = [...row.children], was = calm ? [] : kids.map(k => [k.offsetLeft, k.offsetTop]); row.prepend(node); while (row.children.length > 8) row.lastElementChild.remove();
    const n = d._ph ? null : $('.n-all i', d); if (n) n.textContent = Math.min(99, +n.textContent + 1);
    if (calm) return;
    kids.forEach((k, i) => { if (!k.isConnected) return; const x = was[i][0] - k.offsetLeft, y = was[i][1] - k.offsetTop; if (x || y) k.animate([{ transform: `translate(${x}px,${y}px)` }, { transform: 'none' }], { duration: 620, easing: ease }); });
    node.animate([{ opacity: 0, transform: `scale(${first ? 1.18 : .7})` }, { opacity: 1, transform: 'none' }], { duration: first ? 420 : 560, easing: ease, fill: 'backwards' });
  }
  const steps = [['win', 'Copied on Windows.', () => things.colour()], ['iphone', 'Shared from the iPhone.', () => things.photo('still', 'Desk.jpg')], ['mac', 'Copied on the Mac.', () => things.text('Table for six, Friday at eight, by the window.')], ['android', 'Shared from the Android phone.', () => things.photo('ridge', 'Ridge.jpg')], ['linux', 'Copied on Linux.', () => things.link('How glaciers carve a valley', 'nps.gov')]];
  let turn = 0, tick = 0;
  function step() {
    const [k, words, thing] = steps[turn++ % steps.length], [card, tile] = thing(), all = Object.keys(devs), pack = d => (d._ph ? tile : card).cloneNode(true);
    $('.from', said).textContent = words; said.classList.remove('done'); void said.offsetWidth; all.forEach(x => devs[x].classList.toggle('source', x === k)); all.forEach(x => devs[x].classList.remove('has')); devs[k].classList.add('has');
    put(devs[k], pack(devs[k]), true);
    const rest = all.filter(x => x !== k).sort((a, b) => Math.abs(devs[a].offsetLeft - devs[k].offsetLeft) - Math.abs(devs[b].offsetLeft - devs[k].offsetLeft));
    if (calm) { rest.forEach(x => put(devs[x], pack(devs[x]))); said.classList.add('done'); return; }
    rest.forEach((x, i) => setTimeout(() => { put(devs[x], pack(devs[x])); devs[x].classList.add('has'); if (i === rest.length - 1) said.classList.add('done'); }, 900 + i * 110));
  }
  if (calm) step(); else seen(fleet, on => { clearInterval(tick); if (on && !document.hidden) { setTimeout(step, turn ? 300 : 500); tick = setInterval(() => document.hidden || step(), 3600); } }, .3);

  /* ---------- One photo, and how much of it is Slipstream: areas are megabytes of the picture as it sits in memory ---------- */
  const mem = $('.mem'), pic = $('.photo', mem), lit = $('.lit', mem), tag = $('.tag', mem), PW = 2560, PH = 1707, px = mb => mb * 1048576 / 4;
  let at = 0, beat = 0;                 // 0 the whole photo, 1 the Shelf open, 2 the Shelf closed
  function frameUp() {
    const W = pic.offsetWidth, H = pic.offsetHeight, wide = W > 860, k = wide ? Math.max(W / PW, H / PH) : W * 1.9 / PW, iw = PW * k, ih = PH * k, ox = wide ? (W - iw) * .5 : (W - iw) * .475, oy = wide ? (H - ih) * .48 : 0;
    for (const i of $$('img', pic)) i.style.cssText = `width:${iw}px;height:${ih}px;left:${ox}px;top:${oy}px;` + (i === lit ? i.style.clipPath && 'clip-path:' + i.style.clipPath : '');
    mem.dataset.at = at; if (!at) { lit.style.clipPath = 'inset(0 round 0)'; tag.style.transform = `translate(${W - 220}px,${H + 20}px)`; return; }
    const open = at === 1, area = px(open ? 6 : 1) * k * k, left = ox + iw * (wide ? .338 : .345), top = oy + ih * .447;      // the Earth sits just inside the corner they share
    let w, h, x, y;
    if (wide) { w = open ? Math.min(W - left - 40, Math.sqrt(area * 1.72)) : Math.sqrt(area * 2.05); h = area / w; x = left; y = open ? Math.max(70, Math.min(top - h * .42, H - h - 76)) : top; }
    else { w = open ? W - 24 : Math.sqrt(area * 2.1); h = area / w; x = open ? 12 : (W - w) / 2; y = open ? 12 : top; }
    lit.style.clipPath = `inset(${y - oy}px ${iw - (x - ox) - w}px ${ih - (y - oy) - h}px ${x - ox}px round ${open ? 18 : 12}px)`; tag.style.transform = `translate(${x}px,${y + h + 12}px)`; 
  }
  frameUp(); addEventListener('resize', frameUp);
  if (!calm) seen(mem.firstElementChild, on => { clearTimeout(beat); mem.classList.toggle('on', on); if (!on) return; at = 0; frameUp(); const next = () => { at = (at + 1) % 3; frameUp(); beat = setTimeout(next, [2200, 3200, 5200][at]); }; beat = setTimeout(next, 1500); }, .5); else { at = 2; frameUp(); }
})();
