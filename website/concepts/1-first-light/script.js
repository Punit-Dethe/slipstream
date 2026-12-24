(() => {
  const root = document.documentElement, $ = (s, r = document) => r.querySelector(s), $$ = (s, r = document) => [...r.querySelectorAll(s)];
  const calm = matchMedia('(prefers-reduced-motion: reduce)').matches, wide = matchMedia('(min-width: 861px)');
  const clamp = (v, a = 0, b = 1) => Math.min(b, Math.max(a, v)), span = (p, a, b) => clamp((p - a) / (b - a)), mix = (a, b, t) => a + (b - a) * t;
  const io = t => t < .5 ? 4 * t * t * t : 1 - Math.pow(-2 * t + 2, 3) / 2, smooth = t => t * t * (3 - 2 * t);
  root.classList.add('on'); if (!calm) root.classList.add('js');

  /* ---------- The Shelf's outline, at any size, on any edge (notch.slint) ---------- */
  function outline(edge, W, H, pad, L, D, f, c, off) {
    const at = { top: (a, d) => [W / 2 + a, d], bottom: (a, d) => [W / 2 + a, H - d], left: (a, d) => [d, H / 2 + a], right: (a, d) => [W - d, H / 2 + a] }[edge];
    const m = (a, d) => at(a, d + off).map(v => (v + pad).toFixed(2)).join(' '), h = L / 2, b = h - f, k = .5523, q = c * (1 - k);
    if (!f) return `M${m(-h, c)}C${m(-h, q)} ${m(-h + q, 0)} ${m(-h + c, 0)}L${m(h - c, 0)}C${m(h - q, 0)} ${m(h, q)} ${m(h, c)}L${m(h, D - c)}C${m(h, D - q)} ${m(h - q, D)} ${m(h - c, D)}L${m(-h + c, D)}C${m(-h + q, D)} ${m(-h, D - q)} ${m(-h, D - c)}Z`;
    return `M${m(-h, 0)}C${m(-h + f * k, 0)} ${m(-b, f * (1 - k))} ${m(-b, f)}L${m(-b, D - c)}C${m(-b, D - q)} ${m(-b + q, D)} ${m(-b + c, D)}L${m(b - c, D)}C${m(b - q, D)} ${m(b, D - q)} ${m(b, D - c)}L${m(b, f)}C${m(b, f * (1 - k))} ${m(h - f * k, 0)} ${m(h, 0)}Z`;
  }

  class Panel {                       // grows out of an 88 x 10 notch, on the app's own springs
    constructor(el) { this.el = el; this.body = $('.sh-body', el); this.skin = $('.skin', el); this.inn = $('.sh-in', el); this.r = 0; this.v = 0; this.t = 0; this.shown = null; this.measure(); }
    get edge() { return this.el.dataset.edge; }
    get upright() { return this.edge === 'left' || this.edge === 'right'; }
    unit() { return parseFloat(getComputedStyle($('.sh-search svg', this.el)).fontSize) / 14; }
    measure() { const s = getComputedStyle(this.body); this.u = this.unit(); this.W = parseFloat(s.width); this.H = parseFloat(s.height); if (this.shown !== null) this.draw(); }
    step(dt) {
      if (this.r === this.t && !this.v) { if (this.shown === null) this.rest(); return false; }
      if (calm) { this.r = this.t; this.v = 0; this.rest(); return false; }
      const w = this.t ? 28 : 36, z = this.t ? .75 : 1;
      for (let n = Math.max(1, Math.ceil(dt / .004)), h = dt / n; n--;) { this.v += (w * w * (this.t - this.r) - 2 * z * w * this.v) * h; this.r += this.v * h; }
      if (!this.t && this.r < 0) { this.r = 0; this.v = 0; }
      if (Math.abs(this.r - this.t) < .0008 && Math.abs(this.v) < .02) { this.r = this.t; this.v = 0; this.rest(); return false; }
      this.draw(); return true;
    }
    rest() {
      this.shown = this.r > 0; this.el.classList.remove('live'); this.el.style.visibility = this.shown ? 'visible' : 'hidden';
      this.skin.style.clipPath = this.inn.style.clipPath = this.inn.style.opacity = this.inn.style.transform = this.body.style.transform = ''; this.settled?.();
    }
    draw() {
      if (this.r === this.t && !this.v) return;
      const { u, W, H, r, edge } = this, up = this.upright, fl = this.el.classList.contains('floating'), A = up ? H : W, B = up ? W : H;
      const L = Math.min(88 * u, A) + (A + (fl ? 0 : 32 * u) - Math.min(88 * u, A)) * r, D = (10 * u + (B - 10 * u) * r) * Math.min(1, r / .04);
      this.paint(L, D, fl, (clamp((r - .68) / .31)), 4 * u);
      this.body.style.transform = fl ? this.toward(16 * u * (1 - Math.min(r, 1))) : '';
    }
    toward(n) { const e = this.edge; return `translate3d(${e === 'left' ? -n : e === 'right' ? n : 0}px,${e === 'top' ? -n : e === 'bottom' ? n : 0}px,0)`; }
    paint(L, D, fl, p, slide) {
      const { u, W, H, edge, el } = this, up = this.upright, A = up ? H : W, B = up ? W : H;
      const f = fl ? 0 : Math.min(16 * u, D * .3), c = fl ? Math.min(20 * u, Math.min(D, L) / 2) : Math.min(24 * u, D * .6);
      if (!this.shown || !el.classList.contains('live')) { this.shown = true; el.classList.add('live'); el.style.visibility = 'visible'; }
      this.skin.style.clipPath = `path("${outline(edge, W, H, 40 * u, L, D, f, c, 0)}")`;
      const a = Math.max(0, (A - L + 2 * f) / 2), d = Math.max(0, B - D);
      this.inn.style.clipPath = `inset(${edge === 'bottom' ? d : up ? a : 0}px ${edge === 'left' ? d : up ? 0 : a}px ${edge === 'top' ? d : up ? a : 0}px ${edge === 'right' ? d : up ? 0 : a}px round ${c}px)`;
      this.inn.style.opacity = smooth(p); this.inn.style.transform = this.toward((1 - p) * slide);
    }
  }
  class Note extends Panel {          // the small notice: status_notch.slint
    unit() { return parseFloat(getComputedStyle($('.ok', this.el)).width) / 20; }
    say(lead, who, ms = 1700) { $('.lead', this.el).textContent = lead; $('b', this.el).textContent = who; this.measure(); this.t = 1; this.el.style.setProperty('--tick', 0); this.since = performance.now(); clearTimeout(this.off); this.off = setTimeout(() => { this.t = 0; kick(); }, ms); kick(); }
    step(dt) { const moving = super.step(dt), k = calm ? 1 : clamp((performance.now() - (this.since || 0) - 170) / 230); this.el.style.setProperty('--tick', 1 - (1 - k) ** 3); return moving || (this.t && k < 1); }
    draw() {
      if (this.r === this.t && !this.v) return;
      const p = clamp(this.r), up = this.upright, A = up ? this.H : this.W, B = up ? this.W : this.H;
      this.paint(A * (.84 + .16 * p) + 32 * this.u, B * (.48 + .52 * p), false, clamp((p - .15) / .7), 6 * this.u); this.el.style.opacity = smooth(clamp(p / .6));
    }
    rest() { super.rest(); this.el.style.opacity = ''; }
  }

  /* ---------- What is on it ---------- */
  document.body.append($('#liveT').content.cloneNode(true));
  const heroEl = $('#heroShelf'), liveEl = $('#live'), hero = new Panel(heroEl), live = new Panel(liveEl), note = new Note($('#note')), desk = new Panel($('#deskShelf')), deskNote = new Note($('#deskNote'));
  const lanes = [$('.sh-cards', heroEl), $('.sh-cards', liveEl)], proto = $('.pick', lanes[0]), kinds = $('#kinds').content, drop = $('.drop'), peek = $('.peek');
  let ids = 0, pick = null, first = '';
  const age = at => { const m = Math.floor((Date.now() - at) / 6e4); return m < 1 ? 'now' : m < 60 ? m + 'm' : Math.floor(m / 60) + 'h'; };
  for (const w of $$('.card .w')) { const t = w.textContent.slice(3); w._at = Date.now() - (t === 'now' ? 0 : parseInt(t) * (t.endsWith('h') ? 6e4 * 60 : 6e4)); }
  setInterval(() => $$('.card .w').forEach(w => { const s = ' · ' + age(w._at); if (w.textContent !== s) w.textContent = s; }), 5000);
  const count = () => { for (const l of lanes) $('.n-all i', l.closest('.shelf')).textContent = l.children.length; };
  const dress = c => { c.append($('#acts').content.cloneNode(true)); c.tabIndex = -1; c.setAttribute('role', 'option'); };
  proto.remove(); lanes[1].setAttribute('role', 'listbox'); lanes[1].setAttribute('aria-label', 'Copied items');
  lanes.forEach(l => [...l.children].forEach((c, i) => c.dataset.id = 's' + i)); $$('.card', lanes[1]).forEach(dress); lanes[1].firstElementChild.tabIndex = 0; count();

  const rgbOf = h => [1, 3, 5].map(i => parseInt(h.substr(i, 2), 16));
  const lum = h => { const [r, g, b] = rgbOf(h).map(v => (v /= 255) <= .03928 ? v / 12.92 : ((v + .055) / 1.055) ** 2.4); return .2126 * r + .7152 * g + .0722 * b; };
  const hsl = h => { const [r, g, b] = rgbOf(h).map(v => v / 255), M = Math.max(r, g, b), m = Math.min(r, g, b), l = (M + m) / 2, d = M - m, s = d ? d / (1 - Math.abs(2 * l - 1)) : 0, H = !d ? 0 : M === r ? ((g - b) / d + 6) % 6 : M === g ? (b - r) / d + 2 : (r - g) / d + 4; return `${Math.round(H * 60)}°, ${Math.round(s * 100)}%, ${Math.round(l * 100)}%`; };
  function tint(c, hex, at) {
    c.style.setProperty('--c', hex); $('.hex', c).textContent = hex.toUpperCase();
    if (c.classList.contains('card')) { c.classList.toggle('dk', lum(hex) > .19); $('.rgb', c).textContent = `rgb(${rgbOf(hex).join(', ')})`; $('.w', c)._at = at; $('.w', c).textContent = ' · ' + age(at); }
  }
  const gap = p => (p.upright ? 146 : 184) * p.u;
  const shove = (els, p, n) => { if (!calm && p.r > .5) els.forEach(e => e.animate([{ transform: p.upright ? `translateY(${n}px)` : `translateX(${n}px)` }, { transform: 'none' }], { duration: 420, easing: 'cubic-bezier(.2,.8,.2,1)' })); };
  function add(node) {
    const id = 'n' + ids++, at = Date.now();
    lanes.forEach((l, i) => {
      const c = node.cloneNode(true), p = i ? live : hero; c.dataset.id = id; const w = $('.w', c); w._at = at; w.textContent = ' · now'; if (i) dress(c);
      shove([...l.children], p, -gap(p)); l.prepend(c); l.parentElement.scrollTo(0, 0);
      if (!calm && p.r > .5) c.animate([{ opacity: 0, transform: 'scale(.86)' }, { opacity: 1, transform: 'none' }], { duration: 320, easing: 'cubic-bezier(.2,.8,.2,1)' });
      while (l.children.length > 14) l.lastElementChild.remove();
    });
    rove(lanes[1].firstElementChild, false); count();
  }
  function take(hex, own) {            // one colour, everywhere it turns up later
    pick = hex; const at = Date.now(); if (own) root.classList.add('mine-own');
    if (own) $$('.mine').forEach(e => e.textContent = 'This one is yours, out of the sunrise.');
    $$('.pick').forEach(c => { if (!c.closest('#heroShelf,#live')) tint(c, hex, at); });
    const c = proto.cloneNode(true); tint(c, hex, at); add(c);
  }

  /* ---------- Landing: from where it was copied, up to the edge ---------- */
  const inHero = () => scrollY < M.heroEnd;
  function land(x, y, kind, color, put, auto) {
    const e = inHero() ? 'top' : live.edge; if (note.edge !== e) { note.r = note.t = note.v = 0; note.el.dataset.edge = e; note.measure(); }
    const from = inHero(), done = () => { drop.style.visibility = 'hidden'; put(); if (from === inHero() && (from || !auto) && (from ? hero : live).t < 1) note.say('Saved to', 'All'); };
    if (calm) return done();
    const W = root.clientWidth, H = innerHeight, to = { top: [W / 2, 6], bottom: [W / 2, H - 6], left: [6, H / 2], right: [W - 6, H / 2] }[e], T = (x, y, s) => `translate3d(${x}px,${y}px,0) scale(${s})`;
    drop.className = 'drop ' + kind; drop.style.setProperty('--c', color || '#222'); drop.style.visibility = 'visible';
    const far = Math.hypot(to[0] - x, to[1] - y);
    drop.animate([{ transform: T(x, y, .3), easing: 'cubic-bezier(.2,.9,.3,1)' }, { transform: T(x, y, 1), offset: .24, easing: 'cubic-bezier(.6,0,.72,.6)' }, { transform: T(...to, .42) }], { duration: 420 + far * .42, fill: 'both' }).finished.then(done, done);
  }
  document.addEventListener('copy', () => {
    const s = getSelection(), t = String(s).replace(/\s+/g, ' ').trim(); if (t.length < 2 || !s.rangeCount) return;
    const b = s.getRangeAt(0).getBoundingClientRect(), hex = /^#[0-9a-f]{6}$/i.test(t);
    const put = () => { if (hex) return take(t.toLowerCase(), 1); let c = $('.text', kinds).cloneNode(true), u; try { u = /^https?:\/\/\S+$/.test(t) && new URL(t); } catch { } if (u) { c = $('.link', kinds).cloneNode(true); $('.f b', c).textContent = u.hostname; } $('.t', c).textContent = t.slice(0, 220); add(c); };
    land(clamp(b.x + b.width / 2, 40, root.clientWidth - 40), clamp(b.y + b.height / 2, 40, innerHeight - 40), hex ? '' : 'sheet', t, put);
  });

  /* ---------- The loupe ---------- */
  const open = $('.open'), screen = $('#sunrise'), wallEl = $('.wall', screen), loupe = $('.loupe'), lens = $('canvas', loupe).getContext('2d'), SW = 480, SH = 300;
  let px = null; const smp = new Image(); smp.onload = () => { const c = document.createElement('canvas'); c.width = SW; c.height = SH; const x = c.getContext('2d'); x.drawImage(smp, 0, 0); px = x.getImageData(0, 0, SW, SH).data; first = shade(...ridge()); if (calm) ensure(); kick(); };
  smp.src = 'data:image/webp;base64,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';
  const ridge = () => wide.matches ? [.603, .8] : [.603, .797];
  const cell = (u, v) => { const i = (clamp(Math.floor(v * SH), 0, SH - 1) * SW + clamp(Math.floor(u * SW), 0, SW - 1)) * 4; return px.subarray(i, i + 3); };
  const shade = (u, v) => '#' + [...cell(u, v)].map(n => n.toString(16).padStart(2, '0')).join('');
  function cover() { const W = wallEl.offsetWidth, H = wallEl.offsetHeight, s = Math.max(W / 1.6, H), [ox, oy] = getComputedStyle(wallEl).objectPosition.split(' ').map(v => parseFloat(v) / 100); return { w: s * 1.6, h: s, x: wallEl.offsetLeft + (W - s * 1.6) * ox, y: wallEl.offsetTop + (H - s) * oy }; }
  const uv = (x, y) => { const c = M.cover; return [(x - c.x) / c.w, (y - c.y) / c.h]; }, xy = (u, v) => { const c = M.cover; return [c.x + u * c.w, c.y + v * c.h]; };
  let lensKey = '';
  function look(x, y) {
    loupe.style.translate = `${x}px ${y}px`; if (!px) return; const [u, v] = uv(x, y), key = Math.floor(u * SW) + ',' + Math.floor(v * SH); if (key === lensKey) return; lensKey = key;
    const im = lens.createImageData(13, 13); for (let j = 0; j < 13; j++) for (let i = 0; i < 13; i++) { const c = cell(u + (i - 6) / SW, v + (j - 6) / SH), k = (j * 13 + i) * 4; im.data[k] = c[0]; im.data[k + 1] = c[1]; im.data[k + 2] = c[2]; im.data[k + 3] = 255; }
    lens.putImageData(im, 0, 0); const h = shade(u, v); loupe.style.setProperty('--c', h); $('span', loupe).textContent = h.toUpperCase();
  }
  const ptr = { x: 0, y: 0, own: false, held: 0, p: 0 };
  let free = false, taking = false;
  function snap(x, y, own) {
    if (!px || taking) return; taking = true; look(x, y); const hex = shade(...uv(x, y)), b = screen.getBoundingClientRect(); loupe.classList.add('up'); ptr.held = performance.now() + (own ? 900 : 1e4);
    const go = () => { loupe.classList.add('shut'); setTimeout(() => loupe.classList.remove('up', 'shut'), 260); land(b.left + x, b.top + y, '', hex, () => { taking = false; take(hex, own); }, !own); };
    if (calm) { loupe.classList.remove('up'); go(); } else setTimeout(go, own === 'tap' ? 420 : 40);
    if (own) navigator.clipboard?.writeText(hex.toUpperCase()).catch(() => { });
  }
  const local = e => { const b = screen.getBoundingClientRect(), k = screen.offsetWidth / b.width; return [(e.clientX - b.left) * k, (e.clientY - b.top) * k]; };
  screen.addEventListener('pointermove', e => { if (e.pointerType === 'touch' || !(e.movementX || e.movementY)) return;[ptr.x, ptr.y] = local(e); if (free) { ptr.own = true; ptr.p = cur.o || 0; } kick(); });
  screen.addEventListener('pointerleave', () => { ptr.own = false; kick(); });
  screen.addEventListener('click', e => { if (!(free || calm) || e.target.closest('.shelf')) return; const [x, y] = local(e); snap(x, y, e.pointerType === 'touch' ? 'tap' : 'mouse'); });

  /* ---------- This window's edge ---------- */
  const edgesEl = $('.edges'), lastEl = $('.last'), form = $('.controls'), val = n => form.elements[n].value;
  let hover = false, held = false, mute = '', timer = 0, away = 0, where = '';
  const over = (e, p, m) => { const b = p.body.getBoundingClientRect(); return e.clientX > b.left - m && e.clientX < b.right + m && e.clientY > b.top - m && e.clientY < b.bottom + m; };
  addEventListener('pointermove', e => {
    if (e.pointerType === 'touch') return; const at = inHero(), p = at ? hero : live, b = p.body.getBoundingClientRect(), E = p.edge, x = e.clientX, y = e.clientY;
    const near = (at ? cur.o > .2 && cur.o < .8 : true) && (E === 'top' ? y < 5 : E === 'bottom' ? y > innerHeight - 6 : E === 'left' ? x < 5 : x > root.clientWidth - 6) && (p.upright ? y > b.top - 30 && y < b.bottom + 30 : x > b.left - 30 && x < b.right + 30);
    if (near && !hover && !timer) timer = setTimeout(() => { timer = 0; hover = true; kick(); }, 80); if (!near && timer) { clearTimeout(timer); timer = 0; }
    if (hover) { if (over(e, p, 26) || (!peek.hidden && peek.matches(':hover'))) { clearTimeout(away); away = 0; } else away ||= setTimeout(() => { away = 0; hover = false; kick(); }, 260); }
  }, { passive: true });
  root.addEventListener('mouseleave', () => { if (hover) away ||= setTimeout(() => { away = 0; hover = false; kick(); }, 700); });
  function wants() {
    const vh = innerHeight, e = edgesEl.getBoundingClientRect(), l = lastEl.getBoundingClientRect();
    where = e.top < vh * .22 && e.bottom > vh * .72 ? 'edges' : l.top < vh * .1 ? 'last' : ''; if (where === 'last' && [$('h2', lastEl), $('.end', lastEl)].some(k => { const r = k.getBoundingClientRect(), s = live.body.getBoundingClientRect(); return r.left < s.right && r.right > s.left && r.top < s.bottom + 6 && r.bottom > s.top; })) where = ''; if (mute && mute !== where) mute = '';
    const at = inHero(); if ((at ? hero : live).t && note.t) note.t = 0; live.want = !at && hover || held || (where && !mute);
    if (live.next) live.t = 0; else live.t = live.want ? 1 : 0; if (live.t === 0 && !peek.hidden) shut();
  }
  function place() {                  // new edge or style: close there, open here
    const set = () => { live.next = false; liveEl.dataset.edge = val('edge'); liveEl.classList.toggle('floating', val('style') === 'floating'); live.measure(); for (const s of [$('.pin', edgesEl), lastEl]) s.dataset.win = val('edge'); };
    liveEl.classList.toggle('light', val('theme') === 'light'); note.el.classList.toggle('light', val('theme') === 'light');
    if (live.edge === val('edge') && liveEl.classList.contains('floating') === (val('style') === 'floating')) { live.next = false; return kick(); }
    if (live.r < .02 || calm) { live.r = live.v = 0; live.rest(); set(); } else { live.next = true; live.settled = () => { if (live.next && !live.r) { set(); kick(); } }; }
    kick();
  }
  form.addEventListener('change', place); form.addEventListener('submit', e => e.preventDefault());

  /* cards on the live Shelf: select, star, bin, preview, arrows */
  function rove(c, focus = true) { if (!c) return; $$('.card', lanes[1]).forEach(x => x.tabIndex = x === c ? 0 : -1); if (focus) { c.focus({ preventScroll: true }); c.scrollIntoView({ block: 'nearest', inline: 'nearest' }); } }
  const twins = c => lanes.map(l => $(`[data-id="${c.dataset.id}"]`, l)).filter(Boolean);
  function bin(c) { const n = c.nextElementSibling || c.previousElementSibling, had = c === document.activeElement; twins(c).forEach(t => { const p = t.closest('#live') ? live : hero, rest = []; for (let s = t.nextElementSibling; s; s = s.nextElementSibling) rest.push(s); t.remove(); shove(rest, p, gap(p)); }); count(); if (!peek.hidden) shut(); rove(n, had); }
  const star = c => twins(c).forEach(t => { const on = !$('.fav', t); if (on) { const s = document.createElement('span'); s.className = 'fav'; s.append($('.a-fav svg', $('#acts').content).cloneNode(true)); t.insertBefore(s, $('.f', t)); } else $('.fav', t).remove(); t.classList.toggle('starred', on); });
  $$('.card', lanes[1]).forEach(c => c.classList.toggle('starred', !!$('.fav', c)));
  function shut() { peek.hidden = true; }
  function show(c) {
    if (!peek.hidden && peek._of === c) return shut(); peek._of = c; const X = $('#xI').innerHTML, type = $('.f b', c).textContent, img = $('img', c), hex = $('.hex', c)?.textContent, text = $('.t', c)?.textContent;
    const row = (k, v) => `<dt>${k}</dt><dd><span>${v}</span><button data-copy="${v}">Copy</button></dd>`;
    peek.innerHTML = `<header><span class="chip"></span><span class="sp"></span><button class="x" aria-label="Close">${X}</button></header>` + (hex ? `<div class="sw" style="background:${hex}"></div><dl>${row('HEX', hex)}${row('RGB', rgbOf(hex).join(', '))}${row('HSL', hsl(hex))}</dl>` : img ? '<img alt="">' : '<p class="tx"></p>');
    $('.chip', peek).textContent = type; if (img) $('img', peek).src = img.src; if ($('.tx', peek)) $('.tx', peek).textContent = text;
    const b = live.body.getBoundingClientRect(), u = live.u, W = root.clientWidth, H = innerHeight, g = 8 * u, side = live.upright && W > 700, w = Math.min(559 * u, side ? W - b.width - 6 * g : W - 24), st = peek.style; st.cssText = `width:${w}px;`;
    if (side) { st[live.edge === 'left' ? 'left' : 'right'] = (live.edge === 'left' ? b.right : W - b.left) + g + 'px'; st.top = H / 2 - 170 * u + 'px'; }
    else { st.left = (W - w) / 2 + 'px'; if (live.edge === 'bottom') st.bottom = H - b.top + g + 'px'; else if (live.upright) st.bottom = '12px'; else st.top = b.bottom + g + 'px'; }
    peek.hidden = false;
  }
  peek.addEventListener('click', e => { const b = e.target.closest('button'); if (!b) return; if (b.dataset.copy) { navigator.clipboard?.writeText(b.dataset.copy).catch(() => { }); b.textContent = 'Copied'; setTimeout(() => b.textContent = 'Copy', 1200); } else shut(); });
  liveEl.addEventListener('click', e => { const c = e.target.closest('.card'); if (!c) return; const b = e.target.closest('button'); if (b) return b.className === 'a-del' ? bin(c) : b.className === 'a-fav' ? star(c) : show(c); const on = c.classList.contains('sel'); $$('.sel', liveEl).forEach(x => x.classList.remove('sel')); c.classList.toggle('sel', !on); rove(c); });
  liveEl.addEventListener('wheel', e => { const l = $('.sh-lane', liveEl); if (!live.upright && Math.abs(e.deltaY) > Math.abs(e.deltaX) && l.scrollWidth > l.clientWidth + 2) { l.scrollLeft += e.deltaY; e.preventDefault(); } }, { passive: false });
  let back = null;
  const close = () => { held = hover = false; mute = where; if (liveEl.contains(document.activeElement)) { document.activeElement.blur(); back?.focus?.({ preventScroll: true }); } kick(); };
  addEventListener('keydown', e => {
    if ((e.ctrlKey || e.metaKey) && e.shiftKey && e.code === 'KeyV') { e.preventDefault(); if (live.t) return close(); back = document.activeElement; held = true; mute = ''; kick(); return setTimeout(() => rove(lanes[1].firstElementChild), 60); }
    if (e.key === 'Escape') { if (!peek.hidden) shut(); else if (live.t) close(); return; }
    const c = document.activeElement?.closest?.('#live .card'); if (!c || e.ctrlKey || e.metaKey) return;
    const go = { ArrowRight: c.nextElementSibling, ArrowDown: c.nextElementSibling, ArrowLeft: c.previousElementSibling, ArrowUp: c.previousElementSibling, Home: c.parentElement.firstElementChild, End: c.parentElement.lastElementChild };
    if (e.key in go) { e.preventDefault(); rove(go[e.key]); } else if (e.key === ' ') { e.preventDefault(); show(c); } else if (e.key === 'Delete') bin(c);
  });

  /* ---------- Scenes ---------- */
  const display = $('#display'), blind = $('.blind'), head = $('.head'), cursor = $('.screen>.cursor'), says = $$('.say'), macro = $('.macro'), track = $('.track'), send = $('.hand'), flyer = $('#flyer'), grid = $('#grid'), qs = $('.qs', send), light = $('.hush'), leaf = $('.leaf'), under = $('.under:not(.far)'), far = $('.under.far'), air = $('.air');
  const M = { heroEnd: 0 }, cur = {}; let intro = false;
  function measure() {
    root.classList.toggle('wide', !calm && wide.matches);
    M.vh = open.firstElementChild.offsetHeight; M.vw = root.clientWidth; M.head = head.offsetTop + head.offsetHeight; M.cover = cover();
    [hero, live, note, desk, deskNote].forEach(p => p.measure());
    M.run = 0; if (!calm && wide.matches) { M.run = Math.max(0, track.scrollWidth - M.vw); macro.style.height = M.vh + M.run * 1.15 + 'px'; } else { macro.style.height = ''; track.style.removeProperty('--tx'); }
    const pin = send.firstElementChild.getBoundingClientRect(), r = e => { const b = e.getBoundingClientRect(); return { x: b.left - pin.left, y: b.top - pin.top, w: b.width, h: b.height }; };
    M.qs = r(qs); M.card = r($('.pick', desk.el));
    for (const s of [open, macro, send, light]) { s._top = s.getBoundingClientRect().top + scrollY; s._len = s.offsetHeight - M.vh; }
    M.heroEnd = calm ? 0 : open._top + open._len * .97; const a = air.getBoundingClientRect(), lp = light.firstElementChild.getBoundingClientRect(); const cw = leaf.offsetWidth / 2, ax = a.left - lp.left; M.air = { x: ax, y: a.top - lp.top, rx: Math.max(6, Math.min(ax, M.vw - ax) - cw - 14), ry: Math.max(20, a.top - lp.top - leaf.offsetHeight / 2 - 24) };
  }
  function ensure(x, y) { if (pick || taking || !px) return; if (x === undefined) take(first, false); else snap(x, y, false); }
  function drawOpen(p, was) {
    const small = !wide.matches, z = io(span(p, 0, .19)), s0 = small ? .84 : .8, y0 = Math.max(M.head + (small ? 34 : 54), M.vh * .46);
    display.style.setProperty('--ds', mix(s0, 1, z)); display.style.setProperty('--dy', mix(y0, 0, z) + 'px'); display.style.setProperty('--sr', z > .98 ? '0px' : small ? '3vw' : '1vw');
    const h = span(p, 0, .105); head.style.opacity = 1 - h; head.style.transform = `translate3d(0,${-h * 90}px,0)`; head.style.visibility = h >= 1 ? 'hidden' : '';
    const [rx, ry] = xy(...ridge()), a1 = io(span(p, .215, .315)), a2 = io(span(p, .44, .54));
    const x = mix(mix(M.vw * .3, rx, a1), M.vw * .515, a2), y = mix(mix(M.vh * .36, ry, a1), 4, a2);
    cursor.style.setProperty('--cx', x + 'px'); cursor.style.setProperty('--cy', y + 'px'); cursor.style.setProperty('--co', Math.min(span(p, .2, .225), 1 - span(p, .77, .8)));
    free = p > .2 && p < .5 && hero.r < .1; if (Math.abs(p - ptr.p) > .06) ptr.own = false; root.classList.toggle('free', free && ptr.own); open.classList.toggle('own', free && ptr.own);
    const auto = p > .3 && p < .385 && (was ?? 0) <= p, now = performance.now();
    if (free && ptr.own) { if (now > ptr.held) { look(ptr.x, ptr.y); loupe.classList.add('up'); } } else if (auto && !pick && !taking) { look(x, y); loupe.classList.add('up'); } else if (now > ptr.held || p > .52) loupe.classList.remove('up');
    if (p >= .385 && !pick && px) { if (was !== undefined && was < .5 && p < .5) ensure(rx, ry); else ensure(); }
    const a = Math.min(span(p, .21, .255), 1 - span(p, .45, .485)), b = Math.min(span(p, .56, .6), 1 - span(p, .735, .765));
    [a, b].forEach((o, i) => { says[i].style.setProperty('--o', o); says[i].style.setProperty('--ty', (1 - o) * 14 + 'px'); });
    const d = io(span(p, .785, .91)), sx = (M.vw - hero.W) / 2, u = hero.u;   // the Shelf keeps coming, and its black becomes the page
    blind.style.clipPath = d > 0 ? `inset(0 ${mix(sx, 0, clamp(d * 1.5))}px ${mix(M.vh - hero.H, 0, d)}px ${mix(sx, 0, clamp(d * 1.5))}px round 0 0 ${mix(24 * u, 0, span(d, .8, 1))}px ${mix(24 * u, 0, span(d, .8, 1))}px)` : 'inset(0 50% 100% 50%)';
    heroEl.style.transform = d > 0 ? `translate3d(0,${d * 34}%,0)` : ''; heroEl.style.opacity = d > 0 ? 1 - span(d, .45, .85) : ''; display.style.setProperty('--scrim', Math.max(a, b));
  }
  function drawMacro(p) { if (M.run) track.style.setProperty('--tx', -p * M.run + 'px'); }
  function got(on) {
    if (send.classList.contains('got') === on) return; const kids = [...grid.children], a = kids.map(k => k.getBoundingClientRect()); send.classList.toggle('got', on);
    kids.forEach((k, i) => { const b = k.getBoundingClientRect(); if (!b.width) return; if (!a[i].width) return k.animate([{ opacity: 0, transform: 'scale(.7)' }, { opacity: 1, transform: 'none' }], { duration: 460, easing: 'cubic-bezier(.2,.9,.25,1)' }); k.animate([{ transform: `translate(${a[i].x - b.x}px,${a[i].y - b.y}px)` }, { transform: 'none' }], { duration: 460, easing: 'cubic-bezier(.2,.8,.2,1)' }); });
  }
  function drawSend(p) {
    const q = M.qs, c = M.card, a = io(span(p, .13, .40)), b = span(p, .44, .53), k = .62;
    const sx = c.x + 8, sy = c.y + 16, ex = q.x + q.w / 2 - c.w * k / 2, ey = q.y + q.h / 2 - c.h * k / 2; let x = mix(sx, ex, a), y = mix(sy, ey, a) + Math.sin(a * Math.PI) * c.h * .5, s = mix(1, k, a), o = span(p, .1, .13);
    if (b) { const f = b * b; x = ex + c.w * k / 2 * f; y = ey + c.h * k / 2 * f; s = k * (1 - f); o = 1 - f * f; }
    flyer.style.transform = `translate3d(${x}px,${y}px,0) scale(${Math.max(s, .001)}) rotate(${Math.sin(a * Math.PI) * -4}deg)`; flyer.style.opacity = o;
    desk.el.classList.toggle('drag', p > .1 && p < .56); desk.el.classList.toggle('hot', p > .36 && p < .5);
    desk.t = p > .015 && p < .59 ? 1 : 0; const n = p > .62 && p < .9 ? 1 : 0; if (n && !deskNote.t) { deskNote.since = performance.now(); } deskNote.t = n; got(p > .62);
  }

  /* next to nothing: one card, and the air your cursor moves */
  const L = { x: 0, y: 0, z: 0, vx: 0, vy: 0, vz: 0, a: 0, b: 0, c: -5, va: 0, vb: 0, fly: false, met: false }, gust = { x: 0, y: 0, vx: 0, vy: 0, t: -1 };
  let px0 = null;
  light.addEventListener('pointermove', e => { const n = performance.now(); if (px0 && n - px0.t < 80 && e.pointerType !== 'touch') { const d = Math.max(8, n - px0.t) / 1000; gust.vx = mix(gust.vx, (e.clientX - px0.x) / d, .5); gust.vy = mix(gust.vy, (e.clientY - px0.y) / d, .5); gust.x = e.clientX; gust.y = e.clientY; gust.t = n; L.awake = true; kick(); } px0 = { x: e.clientX, y: e.clientY, t: n }; }, { passive: true });
  let lift = 0, gulped = false;
  function breeze(dt, now) {
    if (calm || !L.awake) return false; const b = light.firstElementChild.getBoundingClientRect(), R = 200, dx = gust.x - (b.left + M.air.x + L.x), dy = gust.y - (b.top + M.air.y + L.y);
    const w = Math.exp(-(dx * dx + dy * dy) / (2 * R * R)) * Math.exp(-(now - gust.t) / 90), sp = Math.min(2600, Math.hypot(gust.vx, gust.vy)), up = L.z > .4;
    for (let n = 4, h = dt / 4; n--;) {
      L.vz += (sp * w * 2.4 - 820) * h; L.vz *= Math.exp(-h * (L.vz > 0 ? 4 : 11)); L.z += L.vz * h; if (L.z <= 0) { L.z = 0; L.vz = 0; } if (L.z > 170) { L.z = 170; L.vz = 0; }
      const g = up ? 1 : 0, sway = g * Math.sin(now / 330) * Math.min(L.z, 60) * 5;
      L.vx += ((clamp(gust.vx, -2200, 2200) * w * 1.9 - L.x * 1.5 * g) + sway) * h; L.vy += (clamp(gust.vy, -2200, 2200) * w * 1.9 - L.y * 1.5 * g) * h; const f = Math.exp(-h * (up ? 1.5 : 16)); L.vx *= f; L.vy *= f; L.x += L.vx * h; L.y += L.vy * h; if (Math.abs(L.x) > M.air.rx) { L.x = Math.sign(L.x) * M.air.rx; L.vx *= -.2; } if (Math.abs(L.y) > M.air.ry) { L.y = Math.sign(L.y) * M.air.ry; L.vy *= -.2; }
      const free = Math.min(1, L.z / 26), ta = clamp(dy / R * sp * w * .03 - L.vy * .05, -19, 19) * free, tb = clamp(-dx / R * sp * w * .03 + L.vx * .055 + sway * .02, -19, 19) * free;
      L.va += ((ta - L.a) * 70 - L.va * 6) * h; L.vb += ((tb - L.b) * 70 - L.vb * 6) * h; L.a = clamp(L.a + L.va * h, -23, 23); L.b = clamp(L.b + L.vb * h, -23, 23); if (!up) { L.a *= Math.exp(-h * 22); L.b *= Math.exp(-h * 22); } L.c = clamp(L.c + L.vx * h * .035 * g, -14, 14);
    }
    hang(); const still = L.z === 0 && Math.abs(L.vx) + Math.abs(L.vy) < 2 && Math.abs(L.a) + Math.abs(L.b) < .05 && w * sp < 60; if (still) L.awake = false; return !still;
  }
  function hang() {
    const q = io(lift), E = live.edge, W = M.vw, H = M.vh, to = { top: [W / 2, -30], bottom: [W / 2, H + 30], left: [-30, H / 2], right: [W + 30, H / 2] }[E], x = mix(L.x, to[0] - M.air.x, q), y = mix(L.y, to[1] - M.air.y, q), z = L.z;
    leaf.style.transform = `translate3d(${x}px,${y - z * .3}px,${z}px) scale(${mix(1, .3, q * q)}) rotateX(${L.a}deg) rotateY(${L.b}deg) rotateZ(${mix(L.c, 0, q)}deg)`; leaf.style.opacity = 1 - span(lift, .93, 1);
    const gone = 1 - span(lift, 0, .3); under.style.transform = `translate3d(${L.x + z * .05}px,${L.y + 5 + z * .16}px,0) scale(${.97 - z * .001}) rotate(${L.c}deg)`; under.style.opacity = .3 * Math.exp(-z / 34) * gone;
    far.style.transform = `translate3d(${L.x + z * .1}px,${L.y + 22 + z * .3}px,0) scale(${.9 + z * .0004}) rotate(${L.c}deg)`; far.style.opacity = (.24 - z * .0005) * gone;
  }
  function drawLight(p) {
    lift = span(p, .5, .8); const g = lift >= 1; if (g !== gulped) { gulped = g; if (g && !live.t && live.r === 0) { live.v = 4.2; live.r = .001; } }
    if (!L.met && p > 0) { L.met = true; L.z = 120; L.x = 26; L.a = 14; L.b = -16; L.awake = true; } hang();
  }

  /* ---------- One loop, and only while something moves ---------- */
  const scenes = calm ? [] : [['o', open, drawOpen], ['m', macro, drawMacro], ['s', send, drawSend], ['l', light, drawLight]];
  let raf = 0, last = 0, lastY = scrollY;
  function frame(now) {
    raf = 0; const dt = Math.min(.034, (now - last) / 1000 || .016); last = now; let busy = false;
    if (!calm) { const v = (scrollY - lastY) / Math.max(dt, .008); lastY = scrollY; if (Math.abs(v) > 60 && cur.l > 0 && lift < .2 && (now - gust.t > 200)) { gust.vx = clamp(v * .06, -260, 260); gust.vy = clamp(-v * .5, -1500, 1500); const b = light.firstElementChild.getBoundingClientRect(); gust.x = b.left + M.air.x - 60; gust.y = b.top + M.air.y + 90; gust.t = now - 110; L.awake = true; } }
    for (const [k, s, draw] of scenes) {
      const g = clamp((scrollY - s._top) / Math.max(1, s._len)), was = cur[k]; let v = was === undefined ? g : was + (g - was) * (1 - Math.exp(-dt * 13));
      if (Math.abs(g - v) < .0004) v = g; else busy = true; if (v !== was || k === 'o' && g > .19 && g < .55) { cur[k] = v; draw(v, was); }
    }
    if (!calm) { const p = cur.o; hero.t = (intro && p < .1) || (p > .54 && p < 1) || (hover && inHero()) ? 1 : 0; }
    wants(); for (const p of [hero, live, note, desk, deskNote]) if (p.step(dt)) busy = true;
    if (breeze(dt, now)) busy = true; if (loupe.classList.contains('up') || now < ptr.held && ptr.held - now < 1000) busy = true;
    if (busy) kick(); else last = 0;
  }
  function kick() { raf ||= requestAnimationFrame(frame); }
  function reset() { measure(); for (const k in cur) if (k !== 'o') delete cur[k]; kick(); }
  addEventListener('scroll', kick, { passive: true }); let rt; addEventListener('resize', () => { clearTimeout(rt); rt = setTimeout(reset, 60); }); wide.addEventListener('change', reset);
  if (calm) { hero.r = hero.t = 1; desk.r = desk.t = 1; }
  place(); for (const s of [$('.pin', edgesEl), lastEl]) s.dataset.win = val('edge');
  reset(); hero.rest(); addEventListener('load', () => { reset(); (window.requestIdleCallback || setTimeout)(() => $$('img[loading]').forEach(i => { i.loading = 'eager'; i.decode?.().catch(() => { }); })); }); document.fonts?.ready.then(reset); setTimeout(() => { intro = true; kick(); }, 650);
})();
