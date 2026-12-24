(() => {
  const { $, $$, calm, clamp, span, mix, io, out, html, card, shelf, home, clips, loop, kick, through, seen, Panel } = kit, root = document.documentElement;
  if (!calm) root.classList.add('js');
  const img = n => `img/${n}.webp`, cut = (n, w, bg) => { const c = card({ kind: 'photo', img: img(n), when: w }); c.classList.add('cut'); if (bg) c.style.background = bg; return c; };
  const narrow = () => innerWidth <= 860;

  /* ---------- 1. loose things, then a row of them ---------- */
  // x, y: where the middle is, in hundredths of the stage. h: height, in hundredths of its shorter measure. d: how near it is. m: the same on a phone.
  const T = [
    { n: 'lamp', x: 11.5, y: 63, h: 47, d: 1.5, m: [13, 90, 34], c: () => cut('lamp', 'now', '#e8e3d6') },
    { n: 'fuji', print: 1, x: 85.500, y: 22, h: 25, d: .8, m: [88, 17, 22], c: () => card({ kind: 'photo', img: img('fuji'), when: '2m' }) },
    { hex: '#e2502f', x: 69, y: 11, h: 8, d: .5, m: [30, 27, 7], c: () => card({ kind: 'colour', hex: '#e2502f', when: '6m' }) },
    { n: 'teapot', x: 32, y: 89, h: 27, d: 1.1, m: [52, 92, 20], c: () => cut('teapot', '11m', '#dfe5ea') },
    { sel: 'Seats 14A and 14B,<br>on the window side.', x: 31.500, y: 11, h: 6.500, d: .5, m: [44, 12, 7], c: () => card({ kind: 'text', text: 'Seats 14A and 14B, on the window side.', when: '19m' }) },
    { n: 'rose', x: 69, y: 86, h: 40, d: 1.2, m: [89, 83, 27], c: () => cut('rose', '34m', '#f1e6e2') },
    { n: 'chair', x: 90, y: 68, h: 52, d: 1.6, m: [88, 102, 28] },
    { n: 'birds', x: 10.500, y: 25, h: 30, d: .7, m: [15, 16, 22] },
    { n: 'jar', x: 51, y: 101, h: 22, d: 1.4, m: [33, 103, 14] },
    { hex: '#2f5f8f', x: 23.500, y: 58, h: 5, d: .4, m: [5, 38, 5] },
    { site: 'clevelandart.org', x: 74.500, y: 56, h: 5, d: .5, m: [72, 27, 5] },
  ];
  const G = $('.gather'), stage = $('.stage', G), pile = $('.loose', G), title = $('.title', G), then = $('.then', G);
  const top = shelf({}), lane = $('.sh-cards', top); $('.home-edge', G).append(top);
  for (const t of T) {
    t.el = html(t.n ? `<div class="it${t.print ? ' print' : ''}"><img src="${img(t.n)}" alt=""></div>` : t.hex ? `<div class="it chip" style="background:${t.hex}"></div>` : t.sel ? `<div class="it sel"><span>${t.sel}</span></div>` : `<div class="it site"><i></i>${t.site}</div>`);
    pile.append(t.el); if (t.c) { t.card = t.c(); lane.append(t.card); }
  }
  lane.append(card({ kind: 'secret', when: '1h' }), card({ kind: 'link', text: 'Open collection', site: 'clevelandart.org', when: '2h' }));
  const panel = new Panel(top); let mx = 0, my = 0, px = 0, py = 0, open = false;
  addEventListener('pointermove', e => { mx = e.clientX / innerWidth - .5; my = e.clientY / innerHeight - .5; kick(); }, { passive: true });
  function lay() {
    const W = stage.clientWidth, H = calm ? innerHeight : stage.clientHeight, small = narrow(), s = small ? Math.min(H * .72, W * 1.3) : Math.min(H, W * .6), o = stage.getBoundingClientRect(); T.W = W; T.H = H;
    panel.measure();
    for (const t of T) {
      const [x, y, h] = small ? t.m : [t.x, t.y, t.h], i = t.n && $('img', t.el); t.h0 = h * s / 100; t.el.style.setProperty('--h', t.h0 * (t.sel ? .72 : 1) + 'px');
      const ar = i ? (i.naturalWidth || 1) / (i.naturalHeight || 1) : t.hex ? 1 : 0; t.el.style.height = t.site ? t.h0 + 'px' : t.sel ? 'auto' : t.h0 + 'px'; t.el.style.width = ar ? t.h0 * ar + 'px' : t.site ? t.h0 * 4.7 + 'px' : 'max-content';
      t.w = t.el.offsetWidth; t.hh = t.el.offsetHeight; t.cx = x * W / 100; t.cy = y * H / 100;
      const c = t.card || T[4].card, b = c.getBoundingClientRect(), r = { x: b.left - o.left, y: b.top - o.top, w: b.width, h: b.height };
      if (t.card && t.n && !t.print) { const iw = r.w * .82, ih = r.h * .8, k = Math.min(iw / t.w, ih / t.hh); t.to = { x: r.x + r.w * .5, y: r.y + r.h * .47, k }; }
      else t.to = { x: r.x + r.w / 2 + (t.card ? 0 : r.w * .9), y: r.y + r.h / 2, k: r.w / Math.max(t.w, t.hh * 1.28) * (t.card ? 1 : .5) };
      if (t.to.x > r.w * 4.6 + (W - Math.min(W, panel.W)) / 2 + 40) t.to.fade = 1;
    }
  }
  function gather(dt, now) {
    if (calm) return false; const p = through(G); if (G.getBoundingClientRect().bottom < -50) { if (panel.r) { panel.t = 0; } return panel.step(dt); }
    px += (mx - px) * Math.min(1, dt * 4); py += (my - py) * Math.min(1, dt * 4);
    T.forEach((t, i) => {
      const k = io(span(p, .12 + i * .022, .46 + i * .022)), free = 1 - k, s = now / 1000;
      const bx = Math.sin(s * .37 + i * 2.1) * 5 * t.d, by = Math.cos(s * .43 + i * 1.7) * 7 * t.d;
      const x = mix(t.cx, t.to.x, k) + (bx - px * 46 * t.d) * free, y = mix(t.cy, t.to.y, k) + (by - py * 34 * t.d) * free - Math.sin(k * Math.PI) * T.H * .05;
      t.el.style.transform = `translate3d(${(x - t.w / 2).toFixed(2)}px,${(y - t.hh / 2).toFixed(2)}px,0) scale(${mix(1, t.to.k, k).toFixed(4)}) rotate(${(Math.sin(s * .3 + i) * .8 * free).toFixed(3)}deg)`;
      const down = k > .985 && panel.r > .9; if (t.card) t.card.classList.toggle('wait', !down);
      t.el.style.opacity = down && t.card ? 0 : t.card && !t.to.fade ? 1 : 1 - span(k, .62, .95);
      t.el.style.borderRadius = t.hex ? mix(50, 11, k) + '%' : '';
    });
    const a = 1 - span(p, .07, .2); title.style.opacity = a; title.style.visibility = a ? 'visible' : 'hidden'; title.style.translate = `0 ${-(1 - a) * 5}vh`;
    const b = span(p, .62, .74); then.style.opacity = b; then.style.visibility = b ? 'visible' : 'hidden'; then.style.translate = `0 ${(1 - out(b)) * 6}vh`;
    panel.t = p > .27 && p < .95 ? 1 : 0; panel.step(dt); return true;
  }

  /* ---------- 2. the sentence ---------- */
  const long = $('.long'), O = { rose: `<img src="${img('wildrose')}" alt="">`, link: `<span class="pillo">${kit.use('i-globe')}clevelandart.org</span>`, secret: '<span class="pillo">••••••••</span>' };
  $$('.o', long).forEach(o => o.innerHTML = O[o.dataset.o] || '');
  const words = []; [...long.childNodes].forEach(n => { if (n.nodeType !== 3) return words.push(n); const f = document.createDocumentFragment(); n.data.split(/(\s+)/).forEach(w => { if (!w.trim()) return f.append(w && ' '); const s = document.createElement('span'); s.className = 'w'; s.textContent = w; words.push(s); f.append(s); }); n.replaceWith(f); });
  function read() { if (calm) return false; const b = long.getBoundingClientRect(); if (b.top > innerHeight || b.bottom < -200) return false; const n = span(innerHeight * .74 - b.top, 0, b.height + innerHeight * .12) * words.length; words.forEach((w, i) => w.classList.toggle('lit', i < n)); return false; }
  if (calm) words.forEach(w => w.classList.add('lit'));

  /* ---------- 3. collections ---------- */
  // x: left edge, b: bottom, w: width, in hundredths of the picture
  const C = [
    { n: 'Kitchen', t: '#ccdbe4', o: [['plate', 62, 27, 25, 0], ['bowl', 82, 17, 16, 1], ['teapot-round', 49, 13, 21, 1], ['teapot', 71, 8, 16.500, 1]] },
    { n: 'Living room', t: '#f0cd93', o: [['chair', 76, 14, 19.500, 1], ['lamp', 56, 11, 18, 1], ['jar', 70.500, 7, 10, 1]] },
    { n: 'Garden', t: '#f4cfca', o: [['birds', 77, 40, 19, 0], ['bouquet', 47, 9, 28, 0], ['rose', 74, 4, 18, 0]] },
    { n: 'Prints', t: '#c3d3cd', o: [['rain', 52, 36, 16, 2], ['fuji', 60, 13, 34, 2], ['moon', 82.500, 45, 13.500, 2]] },
  ];
  const sets = $('.sets'), still = $('.still'), names = $('.names'), tint = $('.tint'); let at = -1;
  C.forEach((c, i) => {
    still.append(c.el = html(`<div class="pose">${c.o.map(([n, x, b, w, f], j) => `<div class="th ${f === 1 ? 'floor' : f === 2 ? 'pr' : ''}" data-x="${x}" data-w="${w}" data-b="${b}" style="--dl:${.12 + j * .09}s;z-index:${j}"><img src="${img(n)}" alt="" loading="lazy"></div>`).join('')}</div>`));
    const li = html(`<li><button type="button">${c.n}</button></li>`); names.append(li); c.li = li;
    $('button', li).onclick = () => { if (calm) return show(i); const b = sets.getBoundingClientRect(); scrollTo({ top: b.top + scrollY + (b.height - innerHeight) * (i + .5) / C.length, behavior: 'smooth' }); };
  });
  const pose = () => { const small = narrow(), W = still.clientWidth, H = still.clientHeight, k = small ? W / 52 : Math.min(W, H * 1.9) / 100; $$('.th', still).forEach(e => { let { x, w, b } = e.dataset; if (small && e.closest('.pose') === C[3].el) { x = 47.500 + (x - 49) * .84; w *= .84; b *= .84; } e.style.width = w * k + 'px'; e.style.left = (small ? (x - 47.500) * k : W - (100 - x) * k) + 'px'; e.style.bottom = b * (small ? H * .0052 : H / 100) + 'px'; }); };
  function show(i) { if (i === at) return; at = i; C.forEach((c, j) => { c.el.classList.toggle('on', j === i); c.li.classList.toggle('on', j === i); }); tint.style.setProperty('--t', C[i].t); }
  const browse = () => { if (!calm) show(Math.min(C.length - 1, Math.floor(through(sets) * C.length))); return false; }; show(0);

  /* ---------- 4. one copy, five devices ---------- */
  const S = [
    { n: 'plate', t: '#e6dfe3', add: { kind: 'photo', img: img('plate'), name: 'Plate.jpg' } }, { n: 'lamp-red', t: '#ecdccb', add: { kind: 'photo', img: img('lamp-red'), name: 'Lamp.jpg' } },
    { hex: '#2f6f62', t: '#cfe0da', add: { kind: 'colour', hex: '#2f6f62' } }, { n: 'carnation', t: '#f3dcd9', add: { kind: 'photo', img: img('carnation'), name: 'Carnation.jpg' } },
    { n: 'shell', t: '#e7e2d8', add: { kind: 'photo', img: img('shell'), name: 'Shell.jpg' } }, { n: 'vase-violet', t: '#dcdbe8', add: { kind: 'photo', img: img('vase-violet'), name: 'Vase.jpg' } },
  ];
  const start = [{ kind: 'photo', img: img('fuji'), name: 'Fuji.jpg' }, { kind: 'text', text: 'Seats 14A and 14B, on the window side.' }, { kind: 'colour', hex: '#e2502f' }, { kind: 'photo', img: img('peaches'), name: 'Peaches.jpg' }, { kind: 'link', text: 'Open collection', site: 'clevelandart.org' }, { kind: 'photo', img: img('lotus'), name: 'Lotus.jpg' }, { kind: 'text', text: 'Meeting moved to Thursday, 3 pm.' }, { kind: 'photo', img: img('townhouse'), name: 'Paris.jpg' }];
  const make = o => { const c = card({ ...o, when: 'now' }); if (o.kind === 'photo' && S.some(s => s.add === o)) c.classList.add('cut'); return c; };
  const tray = $('.tray'), row = $('.row'), D = [['mon', 'Windows'], ['lap2 l1', 'Mac'], ['lap2 l2', 'Linux'], ['ph1', 'iPhone'], ['ph2', 'Android']].map(([c, n], i) => {
    const el = html(`<div class="dv2 ${c}"></div>`), d = { el, n };
    if (i < 3) { const s = shelf({ len: i ? 560 : 660, cards: start.slice(0, 5).map(o => ({ ...o, when: '5m' })), tabs: [['All', '', 9], ['Kitchen', 'navy', 4], ['Garden', 'pine', 3]] }), g = html('<div class="glass"></div>'); g.append(s); el.append(g); d.add = o => { const l = $('.sh-cards', s), c = make(o); l.prepend(c); while (l.children.length > 6) l.lastElementChild.remove(); if (!calm) { c.animate([{ opacity: 0, transform: 'scale(.6)' }, { opacity: 1, transform: 'none' }], { duration: 420, easing: 'cubic-bezier(.2,.9,.2,1)' }); [...l.children].slice(1).forEach(e => e.animate([{ transform: `translateX(${-c.offsetWidth * 1.07}px)` }, { transform: 'none' }], { duration: 420, easing: 'cubic-bezier(.2,.8,.2,1)' })); } }; d.spot = () => { const b = $('.sh-cards', s).firstElementChild.getBoundingClientRect(); return b; }; d.glass = g; }
    else { const p = clips(start); el.append(p); d.add = o => { const c = p.add(o); if (S.some(s => s.add === o) && o.img) { c.style.background = '#ece9e2'; $('img', c).style.objectFit = 'contain'; } }; d.spot = () => $('.ph-grid', p).firstElementChild.getBoundingClientRect(); }
    el.append(html(`<b>${n}</b>`)); row.append(el); return d;
  });
  const flyer = s => html(s.n ? `<div class="fly"><img src="${img(s.n)}" alt=""></div>` : `<div class="fly" style="background:${s.hex};border-radius:50%"></div>`);
  function trip(s, a, b, ms, lift) {
    const f = flyer(s); f.style.width = a.width + 'px'; f.style.height = a.height + 'px'; document.body.append(f); const sy = scrollY;
    const k = Math.min(b.width * .82 / a.width, b.height * .8 / a.height), x0 = a.left, y0 = a.top, x1 = b.left + b.width / 2 - a.width / 2, y1 = b.top + b.height * .47 - a.height / 2, ks = a.k || 1;
    const fr = []; for (let i = 0; i <= 24; i++) { const t = i / 24, e = io(t); fr.push({ transform: `translate3d(${mix(x0, x1, e)}px,${mix(y0, y1, e) - Math.sin(Math.PI * e) * lift}px,0) scale(${mix(ks, k, e)})` }); }
    return f.animate(fr, { duration: ms, fill: 'both' }).finished.then(() => { f.remove(); void sy; });
  }
  let busy = false, turn = 0, touched = 0;
  async function copy(i) {
    if (busy) return; busy = true; const s = S[i], b = s.btn, src = D[turn++ % D.length], others = D.filter(d => d !== src);
    if (calm) { D.forEach(d => d.add(s.add)); busy = false; return; }
    const from = b.firstElementChild.getBoundingClientRect(); b.classList.add('away');
    await trip(s, from, src.spot(), 760, 40); src.add(s.add); row.style.setProperty('--sc', s.t); await new Promise(r => setTimeout(r, 380));
    const o = src.spot(), w = from.width, h = from.height, k = Math.min(o.width * .82 / w, o.height * .8 / h), a = { left: o.left + o.width / 2 - w / 2, top: o.top + o.height * .47 - h / 2, width: w, height: h, k };
    await Promise.all(others.map((d, j) => new Promise(r => setTimeout(r, j * 90)).then(() => trip(s, a, d.spot(), 820, innerHeight * .13)).then(() => d.add(s.add))));
    b.classList.remove('away'); if (b.animate) b.animate([{ opacity: 0, transform: 'translateY(12%)' }, { opacity: 1, transform: 'none' }], { duration: 500, easing: 'cubic-bezier(.2,.8,.2,1)' }); busy = false;
  }
  S.forEach((s, i) => { const b = s.btn = html(`<button type="button" aria-label="Copy the ${s.n ? s.n.replace(/-.*/, '') : 'green'}">${s.n ? `<img src="${img(s.n)}" alt="" style="height:${{ carnation: 100, shell: 78, plate: 80 }[s.n] || 96}%">` : `<span class="chipb" style="background:${s.hex}"></span>`}</button>`); b.onclick = () => { touched = performance.now(); copy(i); }; tray.append(b); });
  let auto = 0, next = 0; if (!calm) seen(row, on => { clearInterval(auto); if (on) { const go = () => { if (performance.now() - touched > 6000 || !touched) copy(next++ % 6); }; setTimeout(go, 700); auto = setInterval(go, 4200); } }, .5);

  /* ---------- 5. hand it over ---------- */
  const send = $('.send'), print = $('.print'), phone = home({ wall: img('fireworks'), img: img('fuji'), name: 'Fuji.jpg' }); $('.target').append(phone);
  const qs = html(`<div class="qs"><span class="disc">${kit.use('i-send')}</span><b>Quick Send</b><span class="to">to My phone</span><span class="devs"><span class="dv on">${kit.use('i-phone')}</span><span class="dv">${kit.use('i-laptop')}</span></span></div>`);
  const es = shelf({ len: 760, cards: start.slice(1, 4), cls: 'drag' }); $('.sh-in', es).append(qs); $('.edge').append(es); const ep = new Panel(es); print.append(html('<svg class="hand2" viewBox="0 0 24 24"><path d="M5 2.500v16.200l4.300-4 2.700 6.400 3-1.300-2.700-6.200h5.900z" fill="#000" stroke="#fff" stroke-width="1.500" stroke-linejoin="round"/></svg>'));
  let hx = 0, hy = 0, hs = 1, held = null, playing = false, own = false, back = 0; const put = () => print.style.transform = `translate3d(${hx}px,${hy}px,0) scale(${hs}) rotate(${clamp(hx / 120, -3, 3)}deg)`;
  const later = (f, ms) => new Promise(r => setTimeout(() => { f(); r(); }, ms));
  function arm(on) { ep.t = on ? 1 : 0; if (on) ep.measure(); kick(); }
  async function deliver() {
    playing = true; es.classList.add('hot'); const b = qs.getBoundingClientRect(), p = print.getBoundingClientRect(), x = hx, y = hy, s = hs; const tx = x + b.left + b.width / 2 - p.left - p.width / 2, ty = y + b.top + b.height / 2 - p.top - p.height / 2;
    await print.animate([{ transform: `translate3d(${x}px,${y}px,0) scale(${s})`, opacity: 1 }, { transform: `translate3d(${tx}px,${ty}px,0) scale(.12)`, opacity: .2 }], { duration: 300, easing: 'cubic-bezier(.5,0,.8,.5)' }).finished;
    print.classList.add('gone'); print.classList.remove('auto'); es.classList.remove('hot'); arm(false);
    await later(() => phone.classList.add('told'), 420); await later(() => phone.classList.add('tap'), 1700); await later(() => { phone.classList.remove('tap'); phone.classList.add('seen'); }, 260);
    await later(() => { hx = hy = 0; hs = 1; put(); print.classList.remove('gone'); print.animate([{ opacity: 0, transform: 'translateY(40px)' }, { opacity: 1, transform: 'none' }], { duration: 700, easing: 'cubic-bezier(.2,.8,.2,1)' }); }, 1800);
    await later(() => phone.classList.remove('seen', 'told'), 1600); playing = false;
  }
  const over = () => { const b = qs.getBoundingClientRect(), p = print.getBoundingClientRect(), x = p.left + p.width / 2, y = p.top + p.height / 2; return ep.r > .5 && x > b.left - 70 && x < b.right + 90 && y < b.bottom + 90; };
  print.addEventListener('pointerdown', e => { if (e.pointerType === 'touch' || playing) return; e.preventDefault(); own = true; held = { x: e.clientX - hx, y: e.clientY - hy }; print.setPointerCapture(e.pointerId); print.classList.add('held'); arm(true); });
  print.addEventListener('pointermove', e => { if (!held) return; hx = e.clientX - held.x; hy = e.clientY - held.y; hs += (.55 - hs) * .12; put(); es.classList.toggle('hot', over()); });
  const drop = () => { if (!held) return; held = null; print.classList.remove('held'); if (over()) return deliver(); es.classList.remove('hot'); arm(false); cancelAnimationFrame(back); print.animate([{ transform: print.style.transform }, { transform: 'none' }], { duration: 500, easing: 'cubic-bezier(.2,.9,.2,1)' }); hx = hy = 0; hs = 1; put(); };
  print.addEventListener('pointerup', drop); print.addEventListener('pointercancel', drop);
  async function demo() {
    if (playing || held) return; if (calm) { phone.classList.add('told'); return; } playing = true; print.classList.add('auto', 'held'); arm(true); await later(() => { }, 520);
    const b = qs.getBoundingClientRect(), p = print.getBoundingClientRect(), x1 = b.left + b.width / 2 - p.left - p.width / 2, y1 = b.top + b.height * .8 - p.top - p.height / 2, t0 = performance.now(), D = 1150;
    await new Promise(r => { const f = n => { const t = clamp((n - t0) / D), e = io(t); hx = x1 * e; hy = y1 * e - Math.sin(Math.PI * e) * 30; hs = mix(1, .5, e); put(); es.classList.toggle('hot', over()); t < 1 ? requestAnimationFrame(f) : r(); }; requestAnimationFrame(f); });
    print.classList.remove('held'); await deliver();
  }
  $('.again').onclick = () => { own = true; demo(); }; let wait = 0; seen(send, on => { clearTimeout(wait); if (on && !own) wait = setTimeout(() => { if (!own) demo(); }, 1500); }, .7); seen(send, on => { es.parentElement.classList.toggle('here', on); if (!on) arm(false); }, .02);

  /* ---------- 6. the full stop ---------- */
  const stop = $('.stop'), dot = $('.dot'), dotAt = $('.dot-at');
  function full() {
    if (calm) { dotAt.style.color = 'inherit'; dot.style.display = 'none'; return false; } const st = $('.stage', stop).getBoundingClientRect(); if (st.top > innerHeight || st.bottom < 0) return false;
    const b = dotAt.getBoundingClientRect(), fs = parseFloat(getComputedStyle(dotAt).fontSize), W = st.width, H = st.height, r0 = Math.sqrt(W * H * 6 / 16384 / Math.PI), x = b.left + r0 + fs * .035, y = b.top - st.top + dotAt.offsetHeight * .5 + fs * .262 - r0;
    const p = through(stop), g = span(p, .42, .95), R = Math.hypot(Math.max(x, W - x), Math.max(y, H - y)), r = g ? r0 * Math.pow(R * 1.02 / r0, g) : r0;
    dot.style.clipPath = `circle(${r.toFixed(2)}px at ${x.toFixed(2)}px ${y.toFixed(2)}px)`; return false;
  }

  const relay = () => { lay(); if (calm) for (const t of T) t.el.style.transform = `translate(${t.cx - t.w / 2}px,${t.cy - t.hh / 2}px)`; pose(); kick(); }; relay(); addEventListener('resize', relay); addEventListener('load', relay); document.fonts?.ready.then(relay); $$('.it img').forEach(i => i.complete || (i.onload = relay));
  loop(gather); loop(read); loop(browse); loop(full); loop(dt => ep.step(dt));
})();
