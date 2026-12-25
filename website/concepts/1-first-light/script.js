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
  const bookEl = $('.last .shelf.still').cloneNode(true); bookEl.classList.remove('still'); $('.eve .glass').append(bookEl); const book = new Panel(bookEl);
  const lanes = [$('.sh-cards', heroEl), $('.sh-cards', liveEl)], proto = $('.pick', lanes[0]), kinds = $('#kinds').content, drop = $('.drop'), peek = $('.peek');
  let ids = 0, pick = null, first = '';
  const age = at => { const m = Math.floor((Date.now() - at) / 6e4); return m < 1 ? 'now' : m < 60 ? m + 'm' : Math.floor(m / 60) + 'h'; };
  for (const w of $$('.card .w')) { const t = w.textContent.slice(3); w._at = Date.now() - (t === 'now' ? 0 : parseInt(t) * (t.endsWith('h') ? 6e4 * 60 : 6e4)); }
  setInterval(() => $$('.card .w').forEach(w => { if (!w._at) return; const s = ' · ' + age(w._at); if (w.textContent !== s) w.textContent = s; }), 5000);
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
    pick = hex; root.style.setProperty('--pick', hex); const at = Date.now(); if (own) root.classList.add('mine-own');
    if (own) $$('.mine').forEach(e => e.textContent = 'This one is yours, out of the sunrise.');
    $$('.pick').forEach(c => { if (!c.closest('#heroShelf,#live')) tint(c, hex, at); });
    $('.f-colour').classList.toggle('dk', lum(hex) > .19); const c = proto.cloneNode(true); tint(c, hex, at); add(c);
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
  function cover(wallEl_ = wallEl) { const wallEl = wallEl_, W = wallEl.offsetWidth, H = wallEl.offsetHeight, s = Math.max(W / 1.6, H), [ox, oy] = getComputedStyle(wallEl).objectPosition.split(' ').map(v => parseFloat(v) / 100); return { w: s * 1.6, h: s, x: wallEl.offsetLeft + (W - s * 1.6) * ox, y: wallEl.offsetTop + (H - s) * oy }; }
  const uv = (x, y) => { const c = M.cover; return [(x - c.x) / c.w, (y - c.y) / c.h]; }, xy = (u, v) => { const c = M.cover; return [c.x + u * c.w, c.y + v * c.h]; };
  let lensKey = ''; const slip = window.slip = {};
  function look(x, y) {
    loupe.style.translate = `${x}px ${y}px`; if (!px) return; const [u, v] = uv(x, y), key = Math.floor(u * SW) + ',' + Math.floor(v * SH); if (key === lensKey) return; lensKey = key;
    const im = lens.createImageData(13, 13); for (let j = 0; j < 13; j++) for (let i = 0; i < 13; i++) { const k = (j * 13 + i) * 4, c = cell(u + (i - 6) / SW, v + (j - 6) / SH); im.data[k] = c[0]; im.data[k + 1] = c[1]; im.data[k + 2] = c[2]; im.data[k + 3] = 255; }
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
    where = (cur.m >= .995 && (M.wide ? cur.e < .63 : e.bottom > vh * .72) || calm && e.top < vh * .22 && e.bottom > vh * .72) ? 'edges' : l.top < vh * .1 ? 'last' : ''; if (where === 'last' && [$('h2', lastEl), $('.end', lastEl)].some(k => { const r = k.getBoundingClientRect(), s = live.body.getBoundingClientRect(); return r.left < s.right && r.right > s.left && r.top < s.bottom + 6 && r.bottom > s.top; })) where = ''; if (mute && mute !== where) mute = '';
    const at = inHero(); if ((at ? hero : live).t && note.t) note.t = 0; live.want = !at && hover || held || (where && !mute);
    if (live.next) live.t = 0; else live.t = live.want ? 1 : 0; if (live.t === 0 && !peek.hidden) shut();
  }
  function place() {                  // new edge or style: close there, open here
    const set = () => { live.next = false; liveEl.dataset.edge = val('edge'); liveEl.classList.toggle('floating', val('style') === 'floating'); live.measure(); for (const s of [$('.pin', edgesEl), lastEl]) s.dataset.win = val('edge'); };
    liveEl.classList.toggle('light', val('theme') === 'light'); topShelf.classList.toggle('light', val('theme') === 'light'); note.el.classList.toggle('light', val('theme') === 'light');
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
  const display = $('#display'), blind = $('.blind'), head = $('.head'), cursor = $('.screen>.cursor'), says = $$('.say'), macro = $('.macro'), send = $('.hand'), flyer = $('#flyer'), phone = $('.hand .phone'), qs = $('.qs', send);
  const sync = $('.sync'), light = $('.eve'), pinOf = s => s.firstElementChild, sky = $('.sky'), bez = $('.bez'), mid = $('.mid'), win = $('.win'), iph = $('.iphone'), deskBox = $('.desk'), sendCopy = $('.copy', send), syncCopy = $('.copy', sync), lightCopy = $('.copy', light), plume = $('.plume'), bookBox = $('.book'), dusk = $('.dusk'), sides = [[$('.linux'), -34, 6], [$('.mac'), 34, 6], [iph, 30, 4], [$('.android'), 26, 4]];
  const ink = $('.ink'), hail = $('.hail'), folds = $$('.fold'), find = $('.find'), heap = $('.heap'), field = $('.field .q'), topShelf = $('.last .shelf.still').cloneNode(true); topShelf.classList.remove('still'); ink.append(topShelf); const topCards = $$('.card', topShelf);
  { const card = (kind, k, inner, src, type) => `<div class="card ${kind}" data-k="${k.toLowerCase()}">${inner}<span class="f"><span class="src"><svg aria-hidden="true"><use href="#b-${src}"/></svg></span><b>${type}</b><span class="w"></span></span></div>`, g = (id, y) => `<span class="g" style="--gy:${y}"><svg aria-hidden="true"><use href="#${id}"/></svg></span>`;
    const T = (t, src = 'mail') => card('text', t, `<span class="t">${t}</span>`, src, 'Text'), I = (n, k = '') => card('photo', n + ' image ' + k, `<img src="img/${n}.webp" alt="" loading="lazy">`, 'web', 'Image'), U = (t, h) => card('link', t + ' ' + h, g('i-globe', 17) + `<span class="t">${t}</span>`, 'web', h), F = (t, y) => card('file', t, g('i-doc', 25) + `<span class="t">${t}</span>`, 'dir', y), K = (hex, n) => card('colour' + (lum(hex) > .19 ? ' dk' : ''), hex + ' ' + n, `<span class="rgb">${n}</span><span class="hex">${hex.toUpperCase()}</span>`, 'web', 'Color').replace('data-k', `style="--c:${hex}" data-k`);
    let today = 0; const day = 1, wall = [   // [picture, copied today]
      [F('Lease 2026.pdf', 'PDF'), I('ridge'), T('Gate code is on the fridge.'), T('Dinner is at Mara’s, bring the blue bowl.'), [I('fuji'), day], K('#2f6fd6', 'Blue'), U('How glaciers carve a valley', 'nps.gov'), I('dusk-1200'), F('Boarding pass.pdf', 'PDF'), T('Thank you for the tomatoes!')],
      [T('Seats 14A and 14B, on the window side.'), I('court'), F('Invoice 118.pdf', 'PDF'), T('Meeting moved to Thursday, 3 pm, same room.'), U('Cosmic Cliffs in the Carina Nebula', 'science.nasa.gov'), [I('carina', 'nasa carina nebula.jpg'), day], K('#e2b890', 'Sand'), [I('rain'), day], U('Sourdough, the slow way', 'kingarthurbaking.com'), T('Paint for the hall: eggshell, two tins.')],
      [T('Call the plumber before noon.'), I('dawn-1400'), K('#d95f43', 'Rust'), F('Floor plan.dwg', 'DWG'), K('#6fae8c', 'Sage'), [I('still'), day], T('Thursday market opens at 7.'), U('Blue hour, explained', 'photopills.com'), K('#7a4b8f', 'Plum'), T('Table for six, Friday at eight, by the window.')]];
    heap.innerHTML = wall.map(r => `<div>${r.map(c => c.pop ? c[0].replace('data-k', 'data-day data-k') : c).join('')}</div>`).join('');
    $$('.w', heap).forEach((w, i) => w.textContent = ' · ' + (w.closest('.photo') ? (w.closest('[data-day]') ? ['2h', '4m', '5h', '1h'].at(today++) : ['3d', '6d', '2d', '4d'][i % 4]) : ['9m', '16m', '31m', '1h', '2h', '5h', '1d'][i % 7])); }
  const chips = $('.field .chips'), tells = $$('.tells>div'), found = $('.found'), theOne = $('[data-k*="carina nebula.jpg"]', heap);
  const M = { heroEnd: 0 }, cur = {}; let intro = false;
  function measure() {
    root.classList.toggle('wide', !calm && wide.matches);
    M.vh = open.firstElementChild.offsetHeight; M.vw = root.clientWidth; M.head = head.offsetTop + head.offsetHeight; M.cover = cover();
    [hero, live, note, desk, deskNote, book].forEach(p => p.measure()); M.wide = !calm && wide.matches;
    deskBox.style.height = ''; for (const e of [win, iph, deskBox, phone, bookBox, ...sides.map(s => s[0])]) e.style.transform = '';
    const two = macro.dataset.idea === '2'; macro.style.height = calm ? '' : M.vh * (1 + (two ? LEN2 : LEN)) + 'px'; M.slide = two ? 5.2 / LEN2 : (HEAD + BEAT * 3 + .34) / LEN; topCards.forEach(c => c.style.transform = '');
    { const p = pinOf(macro).getBoundingClientRect(), c = topCards[0].getBoundingClientRect(), t = $('.sh-body', topShelf).getBoundingClientRect(); M.top = { w: t.width, h: t.height }; M.heap = heap.getBoundingClientRect().top - p.top; found.style.height = (found._h = M.vw / 1.728) + 'px'; M.slot = { x: c.left - p.left, y: c.top - p.top, w: c.width, h: c.height }; }
    const pin = send.firstElementChild.getBoundingClientRect(), r = e => { const b = e.getBoundingClientRect(); return { x: b.left - pin.left, y: b.top - pin.top, w: b.width, h: b.height }; };
    M.qs = r(qs); M.card = r($('.photo', desk.el));
    const at = (e, s) => { const p = pinOf(s).getBoundingClientRect(), b = e.getBoundingClientRect(); return { x: b.left - p.left, y: b.top - p.top, w: b.width, h: b.height }; };
    Object.assign(M, { win: at(win, sync), scr: at($('.scr', win), sync), iph: at($('.phone', iph), sync), box: at($('.screen', deskBox), send), desk: at(deskBox, send), phone: at(phone, send), glass: at($('.glass', bookBox), light), book: at(bookBox, light) });
    const lh = lastEl.offsetHeight; Object.assign($('img', dusk).style, { top: -.08 * lh + 'px', height: 1.08 * lh + 'px' });
    for (const s of [open, macro, edgesEl, sync, send, light]) { s._top = s.getBoundingClientRect().top + scrollY; s._len = s.offsetHeight - M.vh; }
    M.heroEnd = calm ? 0 : open._top + open._len * .97;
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
  const vis = (s, on) => pinOf(s).style.visibility = on ? 'visible' : 'hidden';
  /* a layer the size of the window, held inside a smaller frame: t 0 fills the window, t 1 sits in r */
  function port(el, r, t, round) { return hold(el, mix(0, r.x, t), mix(0, r.y, t), mix(M.vw, r.w, t), mix(M.vh, r.h, t), round * t, 0); }
  function hold(el, x, y, w, h, round, ay, ax = .5) {   // ay: which height of the layer stays in view when the frame is flatter than the window
    const W = M.vw, H = el._h || M.vh, k = Math.max(w / W, h / H), tx = x + (w - W * k) * ax, ty = y + (h - H * k) * ay, l = (x - tx) / k, u = (y - ty) / k;
    el.style.transform = `translate3d(${tx}px,${ty}px,0) scale(${k})`; el.style.clipPath = w < W || h < H ? `inset(${u}px ${W - l - w / k}px ${H - u - h / k}px ${l}px round ${round / k}px)` : 'none'; return { x, y, w, h };
  }
  /* The black goes up into the Shelf it came out of. d 0 fills the window, d 1 is the Shelf itself */
  function lift(d) {
    const u = live.u, sx = (M.vw - M.top.w) / 2, x = mix(0, sx, clamp(d * 1.5 - .5)), r = 24 * u * span(d, 0, .2); ink.classList.toggle('up', d >= 1);
    ink.style.clipPath = d > 0 && d < 1 ? `inset(0 ${x}px ${mix(M.vh - M.top.h, 0, 1 - d)}px ${x}px round 0 0 ${r}px ${r}px)` : '';
  }
  function drawMacro(p, was) {
    if (macro.dataset.idea === '2') drawHeap(p); else drawFolds(p);
    const top = live.edge === 'top' && !liveEl.classList.contains('floating');
    if (p >= .995 && top && live.r < 1) { live.r = live.t = 1; live.v = 0; live.rest(); } else if (p < .995 && was >= .995 && top && !hover && !held) { live.r = live.t = live.v = 0; live.rest(); }
    vis(macro, p < .995);
  }
  /* idea 1: each thing fills the window, then lands as the newest card; the older ones make room */
  const LEN = 5, HEAD = 1.35, BEAT = .9;
  function drawFolds(p) {
    const x = p * LEN, h = span(x, .5, .78), S = M.slot, step = 184 * live.u; hail.style.opacity = 1 - h; hail.style.transform = `translate3d(0,${-h * 40}px,0)`; topShelf.style.opacity = span(x, .7, 1); lift(io(span(x, .6, 1.3)));
    const room = [1, 1, 1, 1]; let shown = true;
    folds.forEach((f, i) => {
      const c = folds.length - 1 - i, q = span(x, HEAD + BEAT * i + .34, HEAD + BEAT * i + .9), t = io(q), card = topCards[c]; room[c] = smooth(span(t, .3, .92));
      f.style.visibility = shown && t < 1 ? 'inherit' : 'hidden'; f.style.zIndex = t > 0 ? 8 : 6 - i; f.style.opacity = 1 - span(t, .955, 1); $('.cap', f).style.opacity = 1 - span(q, 0, .3);
      hold(f, S.x * t, S.y * t, mix(M.vw, S.w, t), mix(M.vh, S.h, t), 15 * live.u * Math.min(1, t * 2), .5, f.classList.contains('f-photo') ? .5 : 0); card.style.opacity = span(t, .93, .955); shown = t > 0;
    });
    topCards.forEach((c, i) => { let n = 0; for (let k = 0; k < Math.min(i, 4); k++) n += 1 - room[k]; c.style.transform = n ? `translate3d(${-n * step}px,0,0)` : ''; });
  }
  /* idea 2: a wall of what you copied. One word at first, then filters on top of each other, like the app's own search */
  const LEN2 = 6.05, KIND = { Colors: 'colour', Images: 'photo' }, X = '<svg><use href="#i-close"/></svg>';
  const typed = (w, x, a, b) => w.slice(0, Math.round(w.length * span(x, a, b)));
  function asked(x) {                  // what the search field holds at this point: filters, the word, and whether that word already counts
    if (x < 1.05) return [[], ''];
    if (x < 1.85) return x < 1.4 ? [[], typed('color', x, 1.1, 1.32)] : [['Colors'], ''];
    if (x < 2.6) return [[], x < 2.52 ? typed('thursday', x, 1.92, 2.16) : typed('thursday', 2.6 - x, 0, .08), 1];
    if (x < 2.98) return [[], typed('image', x, 2.66, 2.9)];
    if (x < 3.6) return [['Images'], typed('today', x, 3.24, 3.46)];
    return [['Images', 'Today'], typed('nasa', x, 3.9, 4.08), 1];
  }
  let search = '';
  function drawHeap(p) {
    const x = p * LEN2, [on, q, counts] = asked(x), word = counts && q.length > 2 ? q : '', key = on + '|' + word, grow = io(span(x, 4.38, 4.9)), fly = io(span(x, 5.25, 5.9)), out = span(x, 5.2, 5.4);
    if (field.textContent !== q) field.textContent = q;
    if (chips.children.length !== on.length || on.some((c, i) => chips.children[i].textContent !== c)) { while (chips.children.length && (chips.children.length > on.length || [...chips.children].some((b, i) => b.textContent !== on[i]))) chips.lastElementChild.remove(); for (let i = chips.children.length; i < on.length; i++) chips.insertAdjacentHTML('beforeend', `<b>${on[i]}${X}</b>`); }
    if (key !== search) { search = key; const any = on.length || word; for (const c of $$('.card', heap)) { const hit = on.every(f => f === 'Today' ? 'day' in c.dataset : c.classList.contains(KIND[f])) && c.dataset.k.includes(word); c.classList.toggle('no', !!any && !hit); c.classList.toggle('yes', !!any && hit); } }
    const second = span(x, 2.5, 2.72), third = span(x, 4.38, 4.62); [[1, second], [second, third], [third, 0]].forEach(([i, o], n) => { const e = tells[n]; e.style.opacity = i * (1 - o); e.style.transform = `translate3d(0,${(1 - i) * 22 - o * 22}px,0)`; });
    [...heap.children].forEach((r, i) => {   // on a phone the row slides until its match is in view
      const t = io(span(x, .1 + i * .12, .85 + i * .12)), hit = !M.wide && (r.contains(theOne) && theOne.classList.contains('yes') ? theOne : $('.yes', r)); r.classList.toggle('near', !M.wide && t === 1);
      const at = hit ? M.vw / 2 - hit.offsetLeft - hit.offsetWidth / 2 : (i % 2 ? -1 : 1) * (Math.min(x, 4.38) - 2.5) * M.vw * .03 - (r.offsetWidth - M.vw) / 2; r.style.transform = `translate3d(${at}px,${(1 - t) * M.vh * .7}px,0)`;
    });
    found.style.visibility = grow > 0 && fly < 1 ? 'inherit' : 'hidden'; theOne.style.visibility = grow > 0 ? 'hidden' : ''; heap.style.opacity = 1 - span(grow, 0, .5); topCards.forEach(c => c.style.transform = c.style.opacity = '');
    if (grow > 0) {                    // the match comes forward, then goes to its place on the Shelf
      const P = pinOf(macro).getBoundingClientRect(), c = theOne.getBoundingClientRect(), h = Math.min(M.vh - M.heap - (M.wide ? M.vh * .06 : 84), (M.vw * .9) / 1.728), w = h * 1.728, S = M.slot, sx = S.x + 184 * live.u, m = (a, b, d) => mix(mix(a, b, grow), d, fly);
      hold(found, m(c.left - P.left, (M.vw - w) / 2, sx), m(c.top - P.top, M.heap, S.y), m(c.width, w, S.w), m(c.height, h, S.h), m(15 * live.u, 26, 15 * live.u), .5); found.style.opacity = 1 - span(fly, .955, 1); topCards[1].style.opacity = span(fly, .93, .955);
    }
    find.style.opacity = 1 - out; topShelf.style.opacity = span(x, 5.3, 5.55); lift(io(span(x, 5.2, 6)));
  }
  function drawEdges(p) {              // this window steps back and turns out to be one of five screens
    if (!M.wide) return; const t = io(span(p, .625, .985)), b = M.scr.x - M.win.x, r = port(sky, M.scr, t, 7), g = b * t; $('.wall', sky).style.cssText = t ? `height:${mix(172, 100, t)}%;object-position:50% ${mix(0, 78, t)}%` : ''; mid.style.opacity = 1 - span(t, 0, .16); mid.style.visibility = t > .16 ? 'hidden' : '';
    bez.style.cssText = t ? `visibility:inherit;left:${r.x - g}px;top:${r.y - g}px;width:${r.w + 2 * g}px;height:${r.h + 2 * g}px;border-radius:${16 * t}px` : ''; pinOf(edgesEl).style.opacity = 1 - span(p, .94, 1); pinOf(edgesEl).style.background = 'none'; vis(edgesEl, cur.m > M.slide && p < 1);
  }
  function drawSync(p) {               // the others come in; later the camera walks up to the PC and the phone
    if (!M.wide) return; const t = io(span(p, .08, .37)), u = io(span(p, .66, .985)), vw = M.vw / 100, vh = M.vh / 100, c = span(p, .27, .38) * (1 - span(u, 0, .2)); syncCopy.style.opacity = c; syncCopy.style.transform = `translate3d(0,${(1 - span(p, .27, .38)) * 24 - u * 60}px,0)`;
    sides.forEach(([e, x, y], i) => { const away = e === iph ? 0 : u; e.style.transform = `translate3d(${((1 - t) + away * 1.3) * x * vw}px,${((1 - t) + away) * y * vh}px,0)`; e.style.opacity = 1 - span(away, .3, .8); });
    const S = M.scr, D = M.box, k = mix(1, D.w / S.w, u), lx = S.x + S.w - M.win.x, ly = S.y + S.h - M.win.y; win.style.transformOrigin = iph.style.transformOrigin = '0 0'; win.style.transform = u ? `translate3d(${mix(S.x + S.w, D.x + D.w, u) - k * lx - M.win.x}px,${mix(S.y + S.h, D.y + D.h, u) - k * ly - M.win.y}px,0) scale(${k})` : ''; win.style.zIndex = u ? 3 : ''; win.style.opacity = span(t, .5, .75);
    if (u) { const f = mix(1, M.phone.w / M.iph.w, u); iph.style.transform = `translate3d(${(M.phone.x - M.iph.x) * u}px,${(M.phone.y - M.iph.y) * u}px,0) scale(${f})`; iph.style.zIndex = 4; } else iph.style.zIndex = '';
    for (const e of $$('figcaption', sync)) e.style.opacity = span(t, .8, 1) * (1 - span(u, 0, .15)); pinOf(sync).style.opacity = 1 - span(p, .9, 1); vis(sync, p > 0 && p < 1);
  }
  function drawLight(p) {              // evening. A feather comes down behind the laptop, then its screen becomes the page
    const now = performance.now() / 1000, a = M.wide ? .28 : 0, f = span(p, a * .6 - (M.wide ? 0 : .12), a + (1 - a) * .42), down = 1 - f, z = io(span(p, a + (1 - a) * .6, .992)), sw = Math.sin(f * Math.PI * 3.200) * down, W = M.vw, H = M.vh, G = M.glass;
    plume.style.transform = `translate3d(${sw * W * .2 + Math.sin(now * .5) * 5}px,${-down * H * 1.250 - Math.abs(sw) * H * .05 + Math.sin(now * .7) * 6 - z * H * .5}px,0) rotate(${-7 + sw * 24 + Math.sin(now * .6) * .8}deg)`; plume.style.opacity = 1 - span(z, .1, .6);
    const c = M.wide ? span(p, .4, .48) : span(p, .06, .16); lightCopy.style.opacity = c * (1 - span(z, 0, .16)); lightCopy.style.transform = `translate3d(0,${(1 - c) * 30 - z * H * .3}px,0)`;
    const t = 1 - z, w = mix(W, G.w, t), h = mix(H, G.h, t), k = Math.max(w / G.w, h / G.h), cx = mix(W / 2, G.x + G.w / 2, t), cy = mix(H / 2, G.y + G.h / 2, t), lx = G.x + G.w / 2 - M.book.x, ly = G.y + G.h / 2 - M.book.y;
    bookBox.style.transformOrigin = '0 0'; bookBox.style.transform = z ? `translate3d(${cx - k * lx - M.book.x}px,${cy - k * ly - M.book.y}px,0) scale(${k})` : ''; dusk.style.visibility = z ? 'inherit' : 'hidden'; dusk.style.opacity = span(z, 0, M.wide ? .08 : .1);
    if (z) { const gw = G.w * k, gh = G.h * k, x0 = Math.max(0, cx - gw / 2), y0 = Math.max(0, cy - gh / 2); hold(dusk, x0, y0, Math.min(W, cx + gw / 2) - x0, Math.min(H, cy + gh / 2) - y0, 8 * t, M.wide ? 0 : 1); }
    book.t = p > a + (1 - a) * .1 && z < .02 ? 1 : 0; vis(light, p < 1); if (p > a * .5 && p < 1 && !document.hidden) M.airy = true;
  }
  function got(p) { phone.classList.toggle('told', p > .63); }   // the notice drops in
  function drawSend(all) {
    let p = all; if (M.wide) {
      p = span(all, .196, .804); const o = io(span(all, .805, .955)), c = span(all, .16, .215), B = M.box, G = M.glass, k = mix(1, G.w / B.w, o); sendCopy.style.opacity = c * (1 - span(o, 0, .2)); sendCopy.style.transform = `translate3d(0,${(1 - c) * 24 - o * 60}px,0)`;
      phone.style.transform = `translate3d(${o * 46 * M.vw / 100}px,-50%,0)`; deskBox.style.transformOrigin = '0 0'; deskBox.style.height = o ? mix(B.h, G.h * B.w / G.w, o) + 'px' : ''; deskBox.style.transform = o ? `translate3d(${(G.x - B.x) * o}px,${(G.y - B.y) * o}px,0) scale(${k})` : ''; deskBox.style.setProperty('--strip', 1 - span(o, 0, .5)); pinOf(send).style.opacity = 1 - span(all, .925, 1); vis(send, all > 0 && all < 1);
    }
    const q = M.qs, c = M.card, a = io(span(p, .13, .40)), b = span(p, .44, .53), k = .62;
    const sx = c.x + 8, sy = c.y + 16, ex = q.x + q.w / 2 - c.w * k / 2, ey = q.y + q.h / 2 - c.h * k / 2; let x = mix(sx, ex, a), y = mix(sy, ey, a) + Math.sin(a * Math.PI) * c.h * .5, s = mix(1, k, a), o = span(p, .1, .13);
    if (b) { const f = b * b; x = ex + c.w * k / 2 * f; y = ey + c.h * k / 2 * f; s = k * (1 - f); o = 1 - f * f; }
    flyer.style.transform = `translate3d(${x}px,${y}px,0) scale(${Math.max(s, .001)}) rotate(${Math.sin(a * Math.PI) * -4}deg)`; flyer.style.opacity = o;
    desk.el.classList.toggle('drag', p > .1 && p < .56); desk.el.classList.toggle('hot', p > .36 && p < .5);
    desk.t = p > .015 && p < .59 ? 1 : 0; const n = p > .62 && p < .9 ? 1 : 0; if (n && !deskNote.t) { deskNote.since = performance.now(); } deskNote.t = n; got(p);
  }

  /* ---------- One loop, and only while something moves ---------- */
  const scenes = calm ? [] : [['o', open, drawOpen], ['m', macro, drawMacro], ['e', edgesEl, drawEdges], ['y', sync, drawSync], ['s', send, drawSend], ['l', light, drawLight]];
  let raf = 0, last = 0;
  function frame(now) {
    raf = 0; M.airy = cur.l > .1 && cur.l < 1; const dt = Math.min(.034, (now - last) / 1000 || .016); last = now; let busy = false;
    for (const [k, s, draw] of scenes) {
      const g = clamp((scrollY - s._top) / Math.max(1, s._len)), was = cur[k]; let v = was === undefined ? g : was + (g - was) * (1 - Math.exp(-dt * 13));
      const past = scrollY - s._top, slack = M.vh * .03;   // once its pin has let go (or not yet caught) there is nothing left to ease
      if (Math.abs(g - v) < .0004 || k !== 'o' && (past < -slack || past > s._len + slack)) v = g; else busy = true; if (v !== was || k === 'o' && g > .19 && g < .55 || k === 'l' && M.airy) { cur[k] = v; draw(v, was); }
    }
    if (!calm) { const p = cur.o; hero.t = (intro && p < .1) || (p > .54 && p < 1) || (hover && inHero()) ? 1 : 0; }
    wants(); for (const p of [hero, live, note, desk, deskNote, book]) if (p.step(dt)) busy = true; if (M.airy) busy = true;
    if (loupe.classList.contains('up') || now < ptr.held && ptr.held - now < 1000) busy = true;
    if (busy) kick(); else last = 0;
  }
  if (!calm) {                         // only while we choose: two ideas for the cards
    const box = document.createElement('div'); box.className = 'ideas'; box.innerHTML = '<span>Idea</span><button type="button">1</button><button type="button">2</button>'; pinOf(macro).append(box); const bs = $$('button', box);
    const set = n => { macro.dataset.idea = n; bs.forEach((b, i) => b.setAttribute('aria-pressed', i + 1 === n)); }; let n = 2; try { n = +sessionStorage.cards || 2; } catch { } set(n);
    bs.forEach((b, i) => b.addEventListener('click', () => { set(i + 1); try { sessionStorage.cards = i + 1; } catch { } [...folds, found].forEach(f => f.style.visibility = 'hidden'); reset(); scrollTo({ top: macro._top + M.vh * .02, behavior: 'instant' }); reset(); }));
  }
  function kick() { raf ||= requestAnimationFrame(frame); }
  function reset() { measure(); for (const k in cur) if (k !== 'o') delete cur[k]; kick(); }
  addEventListener('scroll', kick, { passive: true }); let rt; addEventListener('resize', () => { clearTimeout(rt); rt = setTimeout(reset, 60); }); wide.addEventListener('change', reset);
  Object.assign(slip, { root, calm, wide, clamp, span, mix, io, hero, live, desk, note, cover, cur, kick, reset, cursor, display, get pick() { return pick || first || '#e2b88f'; } });
  if (calm) { hero.r = hero.t = 1; desk.r = desk.t = 1; book.r = book.t = 1; phone.classList.add('told'); }
  place(); for (const s of [$('.pin', edgesEl), lastEl]) s.dataset.win = val('edge');
  reset(); hero.rest(); addEventListener('load', () => { reset(); (window.requestIdleCallback || setTimeout)(() => $$('img[loading]').forEach(i => { i.loading = 'eager'; i.decode?.().catch(() => { }); })); }); document.fonts?.ready.then(reset); setTimeout(() => { intro = true; kick(); }, 650);
})();
