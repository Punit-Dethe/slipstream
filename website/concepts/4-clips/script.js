(() => {
  const { $, $$, calm, clamp, span, mix, io, out, smooth, html, card, shelf, home, clips, loop, kick, through, seen, Panel } = kit, root = document.documentElement;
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
    { n: 'words', x: 33, y: 89, h: 12.500, d: 1, m: [66, 79, 8], c: '19m' },
    { n: 'page', x: 71, y: 87, h: 28, d: 1.1, m: [80, 95, 19], c: '34m' },
    { n: 'vector', x: 90.500, y: 68, h: 33, d: 1.4, m: [86, 61, 12] },
    { n: 'term', x: 37, y: 10, h: 6.500, d: .6, m: [30, 26.500, 4.600] },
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

  /* ---------- 3. collections: four pockets, and everything finds its own ---------- */
  // from: middle and height, in hundredths of the stage, wide and on a phone. to: how far beside the pocket's middle and above its front edge, its height there (all in hundredths of the pocket's width), and how it leans
  const M = things.make, BIG = { words: 4.4, term: 3.9 };
  const P = [{ n: 'Ideas', c: '#ccd7ee', b: '#aebcdc' }, { n: 'Snippets', c: '#f4cfb5', b: '#e2b292' }, { n: 'Colors', c: '#f6c0d4', b: '#e79dba' }, { n: 'Trip', c: '#bcdad6', b: '#98c0bb' }];
  const Q = [
    { e: M.moon(), k: 0, from: [9, 27, 32], m: [14, 47, 22], to: [-13, 3, 58, -4] }, { e: M.fan('#3782c5', '#d77bba', '#e4598f', '#e7e0d6', '#a75e19'), k: 2, from: [73, 71, 31], m: [84, 60, 20], to: [10, 1, 56, 5] },
    { e: M.code(), k: 1, from: [27, 75, 29], m: [24, 72, 21], to: [-11, 4, 50, -6] }, { e: M.ticket(), k: 3, from: [50, 63, 14.500], m: [66, 45, 10], to: [9, 3, 34, -9] },
    { e: M.words('Leave more', 'room for sky.'), k: 0, from: [87.500, 24, 11], m: [70, 78, 8], to: [15, 5, 23, 6] }, { e: M.photo('court'), k: 2, from: [7, 74, 24], m: [18, 92, 14], to: [-16, 1, 36, -7] },
    { e: M.photo('fuji'), k: 3, from: [94, 62, 25], m: [90, 91, 14], to: [-14, 11, 40, 5] }, { e: M.term(), k: 1, from: [50, 91, 7], m: [48, 60, 5], to: [12, 4, 11, 7] },
  ];
  const sets = $('.sets'), sst = $('.stage', sets), pockets = $('.pockets');
  P.forEach((p, i) => { p.el = html(`<div class="pocket" style="--c:${p.c};--b:${p.b}"><i class="bk"></i><i class="fr"><b>${p.n}</b><em>0</em></i></div>`); pockets.append(p.el); p.bk = $('.bk', p.el); p.fr = $('.fr', p.el); p.no = $('em', p.el); p.up = p.h = 0; p.fr.onpointerenter = () => { p.h = 1; kick(); }; p.fr.onpointerleave = () => { p.h = 0; kick(); }; });
  Q.forEach((q, i) => { q.el = html('<div class="q"></div>'); q.el.append(q.e); pockets.append(q.el); q.big = BIG[Object.keys(BIG).find(n => q.e.classList.contains(n))] || 1; });
  function pack() {
    const W = sst.clientWidth, H = sst.clientHeight, small = narrow(), s = small ? Math.min(H * .72, W * 1.3) : Math.min(H, W * .6), o = pockets.getBoundingClientRect(); P.W = W; P.H = H;
    P.forEach((p, i) => { const row = small ? i >> 1 : 0; p.bk.style.zIndex = row * 3 + 1; p.fr.style.zIndex = row * 3 + 3; p.x = p.el.offsetLeft; p.y = p.el.offsetTop; p.w = p.el.offsetWidth; p.lip = p.fr.offsetTop; p.row = row; });
    Q.forEach(q => { const [x, y, h] = small ? q.m : q.from, p = P[q.k], [dx, dy, th, r] = q.to; q.e.style.fontSize = h * s / 1000 * q.big + 'px'; q.z = p.row * 3 + 2; q.w = q.el.offsetWidth; q.h = q.el.offsetHeight; q.cx = x * W / 100; q.cy = y * H / 100; q.k1 = th * p.w / 100 / (h * s / 100); q.tx = p.x + p.w * (.5 + dx / 100); q.ty = p.lip - dy * p.w / 100 + (small ? p.w * .02 : 0); q.r = r; });
  }
  function sort(dt, now) {
    const b = sets.getBoundingClientRect(); if (!calm && (b.top > innerHeight || b.bottom < 0)) return false;
    const p = calm ? 1 : span(-b.top, -P.H * .55, b.height - P.H), rise = out(span(p, .16, .4)), t = now / 1000, bump = P.map(() => 0), n = P.map(() => 0);
    Q.forEach((q, i) => {
      const k = calm ? 1 : span(p, .3 + i * .055, .5 + i * .055), a = io(span(k, 0, .68)), c = io(span(k, .5, 1)), free = 1 - a, pk = P[q.k], hov = pk.up * P.H * .035 * k, up = pk.w * .3;
      const x = mix(q.cx, q.tx, a) + Math.sin(t * .4 + i * 1.9) * 6 * free, y = mix(mix(mix(q.cy, Math.min(q.cy, P.H * (narrow() ? .5 : .57)), rise), q.ty - up, a), q.ty, c) + Math.cos(t * .45 + i * 1.3) * 8 * free - hov + (1 - rise) * a * P.H * .5;
      q.el.style.transform = `translate3d(${(x - q.w / 2).toFixed(1)}px,${(y - q.h / 2).toFixed(1)}px,0) scale(${mix(1, q.k1, a).toFixed(4)}) rotate(${(q.r * a + Math.sin(t * .3 + i) * free).toFixed(2)}deg)`;
      const zi = k > .42 ? q.z : 12; if (q.z0 !== zi) q.el.style.zIndex = q.z0 = zi;
      bump[q.k] += Math.sin(Math.PI * span(k, .82, 1)); if (k > .9) n[q.k]++;
    });
    P.forEach((k, i) => { k.up += (k.h - k.up) * Math.min(1, dt * 9); const y = (1 - rise) * P.H * .5; k.bk.style.transform = `translate3d(0,${(y + bump[i] * 3).toFixed(1)}px,0)`; k.fr.style.transform = `translate3d(0,${(y + bump[i] * 7).toFixed(1)}px,0)`; if (k.n0 !== n[i]) k.no.textContent = k.n0 = n[i]; });
    return !calm;
  }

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
    await trip(s, from, src.spot(), 820, 30); src.add(s); await new Promise(r => setTimeout(r, 260)); row.style.setProperty('--sc', s.t); others.forEach(d => d.add(s)); await new Promise(r => setTimeout(r, 700));
    b.classList.remove('away'); if (b.animate) b.animate([{ opacity: 0, transform: 'translateY(12%)' }, { opacity: 1, transform: 'none' }], { duration: 500, easing: 'cubic-bezier(.2,.8,.2,1)' }); busy = false;
  }
  S.forEach((s, i) => { const b = s.btn = html(`<button type="button" aria-label="Copy the ${s.n}"></button>`); s.e.style.fontSize = `calc(var(--th) / 10 * ${s.z})`; b.append(s.e); b.onclick = () => { touched = performance.now(); copy(i); }; tray.append(b); });
  let auto = 0, next = 0; if (!calm) seen(row, on => { clearInterval(auto); if (on) { const go = () => { if (performance.now() - touched > 6000 || !touched) copy(next++ % 6); }; setTimeout(go, 700); auto = setInterval(go, 4200); } }, .5);

  /* ---------- 5 and 6. one laptop: first it hands something to the phone, then it weighs nothing ---------- */
  const hand = $('.hand'), hst = $('.stage', hand), plume = $('.plume'), one = $('.one'), two = $('.two'), lap = $('.laptop'), glass = $('.glass', lap), night = $('.night'), pal = $('.pal'), phone = home({ name: 'Still life.jpg' }); pal.append(phone);
  const shelfCards = (l) => l.map(([n, w]) => things.cards[n](w)), qs = html(`<div class="qs"><span class="disc">${kit.use('i-send')}</span><b>Quick Send</b><span class="to">to My phone</span><span class="devs"><span class="dv on">${kit.use('i-phone')}</span><span class="dv">${kit.use('i-laptop')}</span></span></div>`), tabs = [['All', '', 9], ['Ideas', 'navy', 4], ['Snippets', '', 6], ['Trip', 'pine', 3]];
  const es = shelf({ len: 760, cls: 'drag', tabs, cards: shelfCards([['words', 'now'], ['frame', '2m'], ['swatch', '6m']]) }), ls = shelf({ len: 760, tabs, cards: shelfCards([['code', 'now'], ['frame', '2m'], ['swatch', '6m'], ['words', '19m'], ['page', '34m'], ['key', '1h']]) }); $('.sh-in', es).append(qs);
  const pic = html(`<div class="pic"><img src="${img('still')}" alt=""><svg viewBox="0 0 24 24"><path d="M5 2.500v16.200l4.300-4 2.700 6.400 3-1.300-2.700-6.200h5.900z" fill="#000" stroke="#fff" stroke-width="1.500" stroke-linejoin="round"/></svg></div>`);
  glass.append(ls, es, pic); const ep = new Panel(es), lp = new Panel(ls); let B = null;
  const put = (e, v) => { e.style.opacity = v; e.style.visibility = v ? 'visible' : 'hidden'; };
  function shot() {                 // where everything is while nothing is moved
    lap.style.transform = pic.style.transform = 'none'; const st = hst.getBoundingClientRect(), g = glass.getBoundingClientRect(), l = lap.getBoundingClientRect(), q = qs.getBoundingClientRect(), i = pic.getBoundingClientRect(), c = g.width / glass.offsetWidth;
    B = { x: g.left - l.left + g.width / 2, y: g.top - l.top + g.height / 2, w: g.width, h: g.height, X: l.left - st.left, Y: l.top - st.top, qx: (q.left + q.width / 2 - i.left - i.width / 2) / c, qy: (q.top + q.height * .4 - i.top - i.height / 2) / c };
  }
  function take(dt, now) {
    if (calm) { phone.classList.add('told'); lp.t = 1; lp.step(dt); pic.style.display = es.style.display = 'none'; return false; }
    const b = hand.getBoundingClientRect(); if (b.top > innerHeight || b.bottom < 0) { ep.t = lp.t = 0; phone.classList.remove('told'); return ep.step(dt) || lp.step(dt); }
    if (!B) shot(); const W = hst.clientWidth, H = hst.clientHeight, small = narrow(), p = -b.top / (b.height - H), s = now / 1000;
    const over = io(span(p, .4, .52)), side = 1 - over;                           // from beside the phone to the middle
    const lift = io(span(p, .06, .11)), go = io(span(p, .12, .235)), sink = io(span(p, .245, .28));
    const f = span(p, .42, .66), down = 1 - f, z = io(span(p, .77, .955)), swing = Math.sin(f * Math.PI * 3.200) * down;
    put(one, 1 - span(p, .4, .455)); put(two, span(p, .455, .52) * (1 - span(p, .765, .82))); one.style.translate = `0 ${-over * 8}vh`; two.style.translate = `0 ${(1 - out(span(p, .455, .53))) * 6 - z * 30}vh`;
    plume.style.transform = `translate3d(${(swing * W * .2 + Math.sin(s * .5) * 5).toFixed(1)}px,${(-down * H * 1.250 - Math.abs(swing) * H * .05 + Math.sin(s * .7) * 6 - z * H * .5).toFixed(1)}px,0) rotate(${(-7 + swing * 24 + Math.sin(s * .6) * .8).toFixed(2)}deg)`; plume.style.opacity = 1 - span(z, .1, .6);
    const k = mix(1, Math.max(W / B.w, H / B.h) * 1.060, z), dx = small ? 0 : -W * .13 * side, dy = small ? -H * .15 * side : 0; lap.style.transformOrigin = `${B.x}px ${B.y}px`;
    lap.style.transform = `translate3d(${(dx + (W / 2 - B.X - B.x) * z).toFixed(2)}px,${(dy + (H / 2 - B.Y - B.y) * z + Math.sin(s * .7 + .6) * 4 * f * (1 - z)).toFixed(2)}px,0) scale(${k.toFixed(4)})`;
    pic.style.transform = `translate(${(B.qx * go).toFixed(1)}px,${(B.qy * go - Math.sin(Math.PI * go) * B.h * .05).toFixed(1)}px) scale(${(mix(1, 1.060, lift) * mix(1, .42, go) * mix(1, .2, sink)).toFixed(3)}) rotate(${(-3 * lift * (1 - go)).toFixed(2)}deg)`; pic.style.opacity = 1 - span(sink, .3, 1); pic.classList.toggle('held', p > .05); 
    es.classList.toggle('hot', go > .9 && sink < 1); ep.t = p > .085 && p < .29 ? 1 : 0; ep.step(dt);
    phone.classList.toggle('told', p > .285 && p < .47); const buzz = span(p, .285, .33); pal.style.transform = `translate3d(${(over * W * .4).toFixed(1)}px,${(-Math.sin(Math.PI * buzz) * H * .018).toFixed(1)}px,0)`; put(pal, 1 - span(over, .7, 1));
    night.style.opacity = span(p, .9, .985); lp.t = p > .52 && p < .85 ? 1 : 0; lp.step(dt); return true;
  }

  /* one sheet of paper: its color follows the scroll, so no section has an edge */
  const inks = [[255, 255, 255], [227, 232, 228], [147, 171, 195], [13, 12, 10]]; let paper = '';
  function ink() {
    if (calm) return false; const b = hand.getBoundingClientRect(), H = innerHeight, p = -b.top / (b.height - H), t = smooth(span(b.top, H * .95, H * .15)) + smooth(span(p, .405, .475)) + span(p, .955, .985), i = Math.min(2, Math.floor(t));
    const c = `rgb(${inks[i].map((v, j) => Math.round(mix(v, inks[i + 1][j], t - i))).join(',')})`; if (c !== paper) document.body.style.backgroundColor = paper = c; return false;
  }

  const relay = () => { lay(); if (calm) for (const t of T) t.el.style.transform = `translate(${t.cx - t.w / 2}px,${t.cy - t.hh / 2}px)`; pack(); B = null; ep.measure(); lp.measure(); kick(); }; relay(); addEventListener('resize', relay); addEventListener('load', relay); document.fonts?.ready.then(relay); $$('.it img').forEach(i => i.complete || (i.onload = relay));
  loop(gather); loop(read); loop(sort); loop(take); loop(ink);
})();
