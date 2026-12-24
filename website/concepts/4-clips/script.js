(() => {
  const { $, $$, calm, clamp, span, mix, io, out, html, card, shelf, home, clips, loop, kick, through, seen, Panel } = kit, root = document.documentElement;
  if (!calm) root.classList.add('js');
  const img = n => `img/${n}.webp`, cut = (n, w, bg) => { const c = card({ kind: 'photo', img: img(n), when: w }); c.classList.add('cut'); if (bg) c.style.background = bg; return c; };
  const narrow = () => innerWidth <= 860;

  /* ---------- 1. loose things, then a row of them ---------- */
  // x, y: where the middle is, in hundredths of the stage. h: height, in hundredths of its shorter measure. d: how near it is. m: the same on a phone.
  const T = [
    { n: 'code', x: 12.500, y: 29, h: 27, d: 1.2, m: [24, 14, 17], c: 'now' },
    { n: 'frame', x: 87.500, y: 24, h: 26, d: .9, m: [84, 24, 17], c: '2m' },
    { n: 'swatch', x: 66.500, y: 12, h: 9, d: .5, m: [60, 12, 7], c: '6m' },
    { n: 'moon', x: 11, y: 82, h: 42, d: 1.6, m: [12, 96, 32], c: '11m' },
    { n: 'words', x: 34.500, y: 86, h: 13, d: 1, m: [66, 79, 8], c: '19m' },
    { n: 'page', x: 71, y: 87, h: 28, d: 1.1, m: [80, 95, 19], c: '34m' },
    { n: 'vector', x: 90.500, y: 68, h: 33, d: 1.4, m: [92, 40, 13] },
    { n: 'term', x: 37, y: 10, h: 6.500, d: .6, m: [36, 29, 5] },
    { n: 'key', x: 24, y: 54.500, h: 5, d: .5, m: [16, 72, 4.500] },
    { n: 'ticket', x: 52, y: 101, h: 14, d: .8, m: [50, 104, 9] },
  ];
  const G = $('.gather'), stage = $('.stage', G), pile = $('.loose', G), title = $('.title', G), then = $('.then', G);
  const top = shelf({}), lane = $('.sh-cards', top); $('.home-edge', G).append(top);
  for (const t of T) {
    t.el = html('<div class="it"></div>'); t.el.append(things.make[t.n]());
    pile.append(t.el); if (t.c) { t.card = things.cards[t.n](t.c); lane.append(t.card); }
  }
  lane.append(things.cards.key('1h'));
  const panel = new Panel(top); let mx = 0, my = 0, px = 0, py = 0, open = false;
  addEventListener('pointermove', e => { mx = e.clientX / innerWidth - .5; my = e.clientY / innerHeight - .5; kick(); }, { passive: true });
  function lay() {
    const W = stage.clientWidth, H = calm ? innerHeight : stage.clientHeight, small = narrow(), s = small ? Math.min(H * .72, W * 1.3) : Math.min(H, W * .6), o = stage.getBoundingClientRect(); T.W = W; T.H = H;
    panel.measure();
    for (const t of T) {
      const [x, y, h] = small ? t.m : [t.x, t.y, t.h]; t.h0 = h * s / 100; t.el.firstChild.style.fontSize = t.h0 / 10 * ({ words: 4.4, term: 3.9 }[t.n] || 1) + 'px';
      t.w = t.el.offsetWidth; t.hh = t.el.offsetHeight; t.cx = x * W / 100; t.cy = y * H / 100;
      const c = t.card || T[4].card, b = c.getBoundingClientRect(), r = { x: b.left - o.left, y: b.top - o.top, w: b.width, h: b.height };
      if (t.card && t.n === 'moon') { const iw = r.w * .82, ih = r.h * .8, k = Math.min(iw / t.w, ih / t.hh); t.to = { x: r.x + r.w * .5, y: r.y + r.h * .47, k }; }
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
      if (t.n === 'swatch') t.el.firstChild.style.borderRadius = mix(50, 11, k) + '%';
    });
    const a = 1 - span(p, .07, .2); title.style.opacity = a; title.style.visibility = a ? 'visible' : 'hidden'; title.style.translate = `0 ${-(1 - a) * 5}vh`;
    const b = span(p, .62, .74); then.style.opacity = b; then.style.visibility = b ? 'visible' : 'hidden'; then.style.translate = `0 ${(1 - out(b)) * 6}vh`;
    panel.t = p > .27 && p < .95 ? 1 : 0; panel.step(dt); return true;
  }

  /* ---------- 2. the sentence ---------- */
  const long = $('.long'), O = { pic: `<img src="${img('court')}" alt="">`, code: '<span class="pillo">{ }</span>', link: `<span class="pillo">${kit.use('i-globe')}science.nasa.gov</span>`, secret: '<span class="pillo">••••••••</span>' };
  $$('.o', long).forEach(o => o.innerHTML = O[o.dataset.o] || '');
  const words = []; [...long.childNodes].forEach(n => { if (n.nodeType !== 3) return words.push(n); const f = document.createDocumentFragment(); n.data.split(/(\s+)/).forEach(w => { if (!w.trim()) return f.append(w && ' '); const s = document.createElement('span'); s.className = 'w'; s.textContent = w; words.push(s); f.append(s); }); n.replaceWith(f); });
  function read() { if (calm) return false; const b = long.getBoundingClientRect(); if (b.top > innerHeight || b.bottom < -200) return false; const n = span(innerHeight * .74 - b.top, 0, b.height + innerHeight * .12) * words.length; words.forEach((w, i) => w.classList.toggle('lit', i < n)); return false; }
  if (calm) words.forEach(w => w.classList.add('lit'));

  /* ---------- 3. collections ---------- */
  // x, y: the middle, h: the height, all in hundredths of the picture; r: how it lies
  const M = things.make, BIG = { words: 4.4, term: 3.9 };
  const C = [
    { n: 'Ideas', t: '#d5dbe8', o: [[M.moon(), 67, 33, 50, 2], [M.photo('ridge'), 32, 62, 31, -3], [M.words('Leave more', 'room for sky.'), 64, 77, 11, 1]] },
    { n: 'Snippets', t: '#f3d9c6', o: [[M.code(), 30, 33, 40, -3], [M.timer(), 62, 62, 35, 2], [M.term(), 38, 88, 9.500, -1.500], [M.words('Thanks, I’ll take', 'a look today.'), 76, 24, 7, 1]] },
    { n: 'Colors', t: '#f4d3de', o: [[M.photo('court'), 50, 28, 40, -2], [M.fan('#3782c5', '#d77bba', '#e4598f', '#e7e0d6', '#a75e19'), 52, 72, 40, 0]] },
    { n: 'Trip', t: '#c6dade', o: [[M.photo('fuji'), 54, 32, 45, 2], [M.ticket(), 38, 68, 22, -4], [M.words('Platform 14,', 'the early train.'), 72, 84, 8.500, 1]] },
  ];
  const sets = $('.sets'), still = $('.still'), names = $('.names'); let at = -1;
  C.forEach((c, i) => {
    c.el = html('<div class="pose"></div>'); c.o.forEach(([e, x, y, h, r], j) => { const w = html(`<div class="th" style="--dl:${.1 + j * .09}s;--r:${r}deg;z-index:${j}"></div>`); Object.assign(w, { at: [x, y, h] }); w.append(e); c.el.append(w); }); still.append(c.el);
    const li = html(`<li><button type="button">${c.n}</button></li>`); names.append(li); c.li = li;
    $('button', li).onclick = () => { if (calm) return show(i); const b = sets.getBoundingClientRect(); scrollTo({ top: b.top + scrollY + (b.height - innerHeight) * (i + .5) / C.length, behavior: 'smooth' }); };
  });
  const pose = () => { const W = still.clientWidth, H = still.clientHeight, k = Math.min(W, H) / 100; $$('.th', still).forEach(e => { const [x, y, h] = e.at, c = e.firstChild, b = Object.keys(BIG).find(n => c.classList.contains(n)); c.style.fontSize = h * k / 10 * (BIG[b] || 1) + 'px'; e.style.left = W / 2 + (x - 50) * k + 'px'; e.style.top = H / 2 + (y - 50) * k + 'px'; }); };
  function show(i) { if (i === at) return; at = i; C.forEach((c, j) => { c.el.classList.toggle('on', j === i); c.li.classList.toggle('on', j === i); }); sets.style.setProperty('--t', C[i].t); }
  const browse = () => { if (!calm) show(Math.min(C.length - 1, Math.floor(through(sets) * C.length))); return false; }; show(0);

  /* ---------- 4. one copy, five devices ---------- */
  const logo = 'data:image/svg+xml,' + encodeURIComponent(`<svg xmlns="http://www.w3.org/2000/svg" viewBox="60 58 168 168"><rect x="60" y="58" width="168" height="168" fill="#f1f3f8"/><path fill="#12131c" d="${$('#mark').getAttribute('d')}"/></svg>`);
  const S = [
    { n: 'code block', c: 'code', e: M.code(), z: .92, t: '#efd6cb', add: { kind: 'text', text: '.sunrise {<br>fill: gradient(<br>#16244a, #e8866c' } },
    { n: 'photo', c: 'frame', e: M.photo('court'), z: .72, t: '#f3d5e0', add: { kind: 'photo', img: img('court'), name: 'Courtyard.jpg' } },
    { n: 'color', c: 'swatch', e: M.swatch(), z: .5, t: '#f6d8cf', add: { kind: 'colour', hex: '#f0553a' } },
    { n: 'Moon', c: 'moon', e: M.moon(), z: .96, t: '#d9dbe0', add: { kind: 'photo', img: img('moon'), name: 'Moon.jpg', bg: '#0b0b0d' } },
    { n: 'text', c: 'words', e: M.words(), z: .4 * 4.4, t: '#d6e2f3', add: { kind: 'text', text: 'Let’s take the long way home.' } },
    { n: 'drawing', c: 'vector', e: M.vector(), z: .92, t: '#d8e2f7', add: { kind: 'photo', img: logo, name: 'Logo.svg' } },
  ];
  const start = [{ kind: 'photo', img: img('fuji'), name: 'Fuji.jpg' }, { kind: 'text', text: 'Seats 14A and 14B, on the window side.' }, { kind: 'photo', img: img('still'), name: 'Still life.jpg' }, { kind: 'colour', hex: '#2f6f62' }, { kind: 'link', text: 'Cosmic Cliffs in Carina', site: 'science.nasa.gov' }, { kind: 'photo', img: img('ridge'), name: 'Ridge.jpg' }, { kind: 'text', text: 'Meeting moved to Thursday, 3 pm.' }, { kind: 'photo', img: img('carina'), name: 'Carina.jpg' }];
  const make = s => things.cards[s.c]('now');
  const tray = $('.tray'), row = $('.row'), D = [['mon', 'Windows'], ['lap2 l1', 'Mac'], ['lap2 l2', 'Linux'], ['ph1', 'iPhone'], ['ph2', 'Android']].map(([c, n], i) => {
    const el = html(`<div class="dv2 ${c}"></div>`), d = { el, n };
    if (i < 3) { const s = shelf({ len: i ? 560 : 660, cards: start.slice(0, 5).map(o => ({ ...o, when: '5m' })), tabs: [['All', '', 9], ['Ideas', 'navy', 4], ['Trip', 'pine', 3]] }), g = html('<div class="glass"></div>'); g.append(s); el.append(g); d.add = o => { const l = $('.sh-cards', s), c = make(o); l.prepend(c); while (l.children.length > 6) l.lastElementChild.remove(); if (!calm) { c.animate([{ opacity: 0, transform: 'scale(.6)' }, { opacity: 1, transform: 'none' }], { duration: 420, easing: 'cubic-bezier(.2,.9,.2,1)' }); [...l.children].slice(1).forEach(e => e.animate([{ transform: `translateX(${-c.offsetWidth * 1.07}px)` }, { transform: 'none' }], { duration: 420, easing: 'cubic-bezier(.2,.8,.2,1)' })); } }; d.spot = () => { const b = $('.sh-cards', s).firstElementChild.getBoundingClientRect(); return b; }; d.glass = g; }
    else { const p = clips(start); el.append(p); d.add = o => { const c = p.add(o.add); if (o.add.bg) { c.style.background = o.add.bg; $('img', c).style.objectFit = 'contain'; } }; d.spot = () => $('.ph-grid', p).firstElementChild.getBoundingClientRect(); }
    el.append(html(`<b>${n}</b>`)); row.append(el); return d;
  });
  const flyer = s => { const f = html('<div class="fly"></div>'), c = s.e.cloneNode(true); c.style.fontSize = getComputedStyle(s.e).fontSize; f.append(c); return f; };
  function trip(s, a, b, ms, lift) {
    const f = flyer(s); f.style.width = a.width + 'px'; f.style.height = a.height + 'px'; document.body.append(f); const sy = scrollY;
    const k = Math.min(b.width * .82 / a.width, b.height * .8 / a.height), x0 = a.left, y0 = a.top, x1 = b.left + b.width / 2 - a.width / 2, y1 = b.top + b.height * .47 - a.height / 2, ks = a.k || 1;
    const fr = []; for (let i = 0; i <= 24; i++) { const t = i / 24, e = io(t); fr.push({ transform: `translate3d(${mix(x0, x1, e)}px,${mix(y0, y1, e) - Math.sin(Math.PI * e) * lift}px,0) scale(${mix(ks, k, e)})` }); }
    return f.animate(fr, { duration: ms, fill: 'both' }).finished.then(() => { f.remove(); void sy; });
  }
  let busy = false, turn = 0, touched = 0;
  async function copy(i) {
    if (busy) return; busy = true; const s = S[i], b = s.btn, src = D[turn++ % D.length], others = D.filter(d => d !== src);
    if (calm) { D.forEach(d => d.add(s)); busy = false; return; }
    const from = s.e.getBoundingClientRect(); b.classList.add('away');
    await trip(s, from, src.spot(), 760, 40); src.add(s); row.style.setProperty('--sc', s.t); await new Promise(r => setTimeout(r, 380));
    const o = src.spot(), w = from.width, h = from.height, k = Math.min(o.width * .82 / w, o.height * .8 / h), a = { left: o.left + o.width / 2 - w / 2, top: o.top + o.height * .47 - h / 2, width: w, height: h, k };
    await Promise.all(others.map((d, j) => new Promise(r => setTimeout(r, j * 90)).then(() => trip(s, a, d.spot(), 820, innerHeight * .13)).then(() => d.add(s))));
    b.classList.remove('away'); if (b.animate) b.animate([{ opacity: 0, transform: 'translateY(12%)' }, { opacity: 1, transform: 'none' }], { duration: 500, easing: 'cubic-bezier(.2,.8,.2,1)' }); busy = false;
  }
  S.forEach((s, i) => { const b = s.btn = html(`<button type="button" aria-label="Copy the ${s.n}"></button>`); s.e.style.fontSize = `calc(var(--th) / 10 * ${s.z})`; b.append(s.e); b.onclick = () => { touched = performance.now(); copy(i); }; tray.append(b); });
  let auto = 0, next = 0; if (!calm) seen(row, on => { clearInterval(auto); if (on) { const go = () => { if (performance.now() - touched > 6000 || !touched) copy(next++ % 6); }; setTimeout(go, 700); auto = setInterval(go, 4200); } }, .5);

  /* ---------- 5. hand it over ---------- */
  const send = $('.send'), print = $('.print'), phone = home({ name: 'Still life.jpg' }); $('.target').append(phone);
  const qs = html(`<div class="qs"><span class="disc">${kit.use('i-send')}</span><b>Quick Send</b><span class="to">to My phone</span><span class="devs"><span class="dv on">${kit.use('i-phone')}</span><span class="dv">${kit.use('i-laptop')}</span></span></div>`);
  const es = shelf({ len: 760, cards: start.slice(1, 4), cls: 'drag' }); $('.sh-in', es).append(qs); $('.edge').append(es); const ep = new Panel(es); print.append(html('<svg class="hand2" viewBox="0 0 24 24"><path d="M5 2.500v16.200l4.300-4 2.700 6.400 3-1.300-2.700-6.200h5.900z" fill="#000" stroke="#fff" stroke-width="1.500" stroke-linejoin="round"/></svg>'));
  let hx = 0, hy = 0, hs = 1, held = null, playing = false, own = false, back = 0; const put = () => print.style.transform = `translate3d(${hx}px,${hy}px,0) scale(${hs}) rotate(${clamp(hx / 120, -3, 3)}deg)`;
  const later = (f, ms) => new Promise(r => setTimeout(() => { f(); r(); }, ms));
  function arm(on) { ep.t = on ? 1 : 0; if (on) ep.measure(); kick(); }
  async function deliver() {
    playing = true; es.classList.add('hot'); const b = qs.getBoundingClientRect(), p = print.getBoundingClientRect(), x = hx, y = hy, s = hs; const tx = x + b.left + b.width / 2 - p.left - p.width / 2, ty = y + b.top + b.height / 2 - p.top - p.height / 2;
    await print.animate([{ transform: `translate3d(${x}px,${y}px,0) scale(${s})`, opacity: 1 }, { transform: `translate3d(${tx}px,${ty}px,0) scale(.12)`, opacity: .2 }], { duration: 300, easing: 'cubic-bezier(.5,0,.8,.5)' }).finished;
    print.classList.add('gone'); print.classList.remove('auto'); es.classList.remove('hot'); arm(false);
    await later(() => phone.classList.add('told'), 420);
    await later(() => { hx = hy = 0; hs = 1; put(); print.classList.remove('gone'); print.animate([{ opacity: 0, transform: 'translateY(40px)' }, { opacity: 1, transform: 'none' }], { duration: 700, easing: 'cubic-bezier(.2,.8,.2,1)' }); }, 1800);
    await later(() => phone.classList.remove('told'), 3200); playing = false;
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

  /* ---------- 6. light ---------- */
  const light = $('.light'), lstage = $('.stage', light), plume = $('.plume', light), say = $('.say', light), lap = $('.laptop', light), glass = $('.glass', lap), night = $('.night', light);
  const ls = shelf({ len: 760, tabs: [['All', '', 9], ['Ideas', 'navy', 4], ['Snippets', '', 6], ['Trip', 'pine', 3]] }); $('.sh-cards', ls).append(...['code', 'frame', 'swatch', 'words', 'page', 'key'].map((n, i) => things.cards[n](['now', '2m', '6m', '19m', '34m', '1h'][i]))); glass.append(ls); const lp = new Panel(ls); let lb = null;
  function float(dt, now) {
    if (calm) { lp.t = 1; lp.step(dt); return false; } const st = lstage.getBoundingClientRect(); if (st.top > innerHeight || st.bottom < 0) { lp.t = 0; return lp.step(dt); }
    const b = light.getBoundingClientRect(), W = st.width, H = st.height, p = through(light), s = now / 1000;
    const f = span(-b.top, -H * .75, (b.height - H) * .42), down = 1 - f, z = io(span(p, .56, .94)), swing = Math.sin(f * Math.PI * 3.200) * down;   // a feather swings as it falls, less and less
    plume.style.transform = `translate3d(${(swing * W * .2 + Math.sin(s * .5) * 5).toFixed(1)}px,${(-down * H * 1.050 + Math.abs(swing) * H * -.05 + Math.sin(s * .7) * 6 - z * H * .5).toFixed(1)}px,0) rotate(${(-7 + swing * 24 + Math.sin(s * .6) * .8).toFixed(2)}deg)`; plume.style.opacity = 1 - span(z, .1, .6);
    say.style.opacity = 1 - span(p, .54, .64); say.style.translate = `0 ${-z * 30}vh`;
    lap.style.transform = 'none'; lb ??= (() => { const g = glass.getBoundingClientRect(), l = lap.getBoundingClientRect(); return { x: g.left - l.left + g.width / 2, y: g.top - l.top + g.height / 2, w: g.width, h: g.height, X: l.left - st.left, Y: l.top - st.top }; })();
    const k = mix(1, Math.max(W / lb.w, H / lb.h) * 1.060, z); lap.style.transformOrigin = `${lb.x}px ${lb.y}px`; lap.style.transform = `translate3d(${((W / 2 - lb.X - lb.x) * z).toFixed(2)}px,${((H / 2 - lb.Y - lb.y) * z + Math.sin(s * .7 + .6) * 4 * (1 - z)).toFixed(2)}px,0) scale(${k.toFixed(4)})`;
    night.style.opacity = span(p, .84, .97); lp.t = p > .16 && p < .7 ? 1 : 0; lp.step(dt); return true;
  }

  /* one sheet of paper: its color follows the section under the middle of the screen */
  const sheet = [[sets, () => C[Math.max(0, at)].t], [$('.every'), () => '#fff'], [send, () => '#dfe6ea'], [light, () => through(light) > .8 ? '#0d0c0a' : '#93abc3'], [$('.get'), () => '#0d0c0a']]; let paper = '';
  function ink() { if (calm) return false; let c = '#fff'; for (const [e, f] of sheet) if (e.getBoundingClientRect().top < innerHeight * .55) c = f(); if (c !== paper) document.body.style.backgroundColor = paper = c; return false; }

  const relay = () => { lay(); if (calm) for (const t of T) t.el.style.transform = `translate(${t.cx - t.w / 2}px,${t.cy - t.hh / 2}px)`; pose(); lb = null; lp.measure(); kick(); }; relay(); addEventListener('resize', relay); addEventListener('load', relay); document.fonts?.ready.then(relay); $$('.it img').forEach(i => i.complete || (i.onload = relay));
  loop(gather); loop(read); loop(browse); loop(float); loop(ink); loop(dt => ep.step(dt));
})();
