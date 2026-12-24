/* The clips themselves. make[name]() returns a node; its card is what it turns into on the Shelf. */
window.things = (() => {
  const { html, card } = kit, I = n => `img/${n}.webp`;
  const mark = () => {                 // the logo as a drawing somebody is still editing: its real points and handles
    const d = document.querySelector('#mark').getAttribute('d'); let x = 0, y = 0, a = '', l = '';
    const P = (x, y) => a += `<rect x="${x - 1.15}" y="${y - 1.15}" width="2.3" height="2.3"/>`, H = (x0, y0, x1, y1) => { if (Math.hypot(x1 - x0, y1 - y0) > 1.6) l += `<path d="M${x0} ${y0}L${x1} ${y1}"/><circle cx="${x1}" cy="${y1}" r="1"/>`; };
    for (const [, c, n] of d.matchAll(/([MLC])\s*([-\d.,\s]+)/g)) { const v = n.trim().split(/[\s,]+/).map(Number); if (c === 'C') { H(x, y, v[0], v[1]); H(v[4], v[5], v[2], v[3]); [x, y] = [v[4], v[5]]; } else [x, y] = v; P(x, y); }
    return `<svg viewBox="92 87 104 110"><path d="${d}" fill="#1f6bff14" stroke="#1f6bff" stroke-width=".7"/><g fill="#1f6bff" stroke="#1f6bff" stroke-width=".45">${l}</g><g fill="#fff" stroke="#1f6bff" stroke-width=".6">${a}</g></svg>`;
  };
  const make = {
    code: () => html(`<div class="cl code"><pre>.sunrise <span class="d">{</span>
  fill<span class="d">:</span> gradient<span class="d">(</span>
    <span class="v">#16244a</span><span class="d">,</span>
    <span class="v">#e8866c</span><span class="d">);</span>
<span class="d">}</span></pre></div>`),
    frame: () => html(`<div class="cl frame"><img src="${I('court')}" alt="">${[[0, 0], [50, 0], [100, 0], [0, 50], [100, 50], [0, 100], [50, 100], [100, 100]].map(([x, y]) => `<s style="left:${x}%;top:${y}%"></s>`).join('')}<em>1200 × 900</em></div>`),
    timer: () => html(`<div class="cl code pine"><pre><span class="v">const</span> later <span class="d">=</span> ms <span class="d">=></span>
  <span class="v">new</span> Promise<span class="d">(</span>done <span class="d">=></span>
    setTimeout<span class="d">(</span>done<span class="d">,</span> ms<span class="d">));</span>

<span class="v">await</span> later<span class="d">(</span>300<span class="d">);</span></pre></div>`),
    fan: (...l) => html(`<div class="cl fan">${l.map((c, i) => `<i data-h="${c.toUpperCase()}" style="--c:${c};rotate:${(i - (l.length - 1) / 2) * 19}deg"></i>`).join('')}</div>`),
    photo: n => html(`<div class="cl print"><img src="${I(n)}" alt=""></div>`),
    moon: () => html(`<div class="cl moon"><img src="${I('moon')}" alt=""></div>`),
    words: (...l) => html(`<div class="cl words">${(l.length ? l : ['Let’s take the', 'long way home.']).map(t => `<span>${t}</span>`).join('')}</div>`),
    vector: () => html(`<div class="cl vector">${mark()}</div>`),
    swatch: (c = '#f0553a') => html(`<div class="cl swatch" style="--c:${c}"></div>`),
    term: () => html('<div class="cl term"><i>$</i>git push origin main</div>'),
    page: () => html(`<div class="cl page"><img src="${I('carina')}" alt=""><b>Cosmic Cliffs in Carina</b><span>science.nasa.gov</span></div>`),
    key: () => html(`<div class="cl key"><span><svg viewBox="0 0 24 24"><path d="M6 11h12v9H6ZM8.500 11V8a3.500 3.500 0 0 1 7 0v3"/></svg>••••••••</span></div>`),
    ticket: () => html('<div class="cl ticket"><div><small>Thursday, May 14</small><b>LIS <svg viewBox="0 0 24 12" width=".8em" height=".4em" fill="none" stroke="currentColor" stroke-width="2.200" stroke-linecap="round" stroke-linejoin="round"><path d="M1 6h21M17 1l5 5-5 5"/></svg> HND</b><small>Seats 14A and 14B</small></div><div><span class="bar2"></span></div></div>'),
    flower: () => html(`<div class="cl flower"><img src="${I('wildrose')}" alt=""></div>`),
  };
  const cards = {
    code: w => card({ kind: 'code', text: '.sunrise {<br>&nbsp; fill: gradient(<br>&nbsp;&nbsp;&nbsp; #16244a, #e8866c);', label: 'CSS', when: w }),
    frame: w => card({ kind: 'photo', img: I('court'), when: w, src: 'pic' }), moon: w => cut('moon', w, '#0b0b0d'), flower: w => cut('wildrose', w, '#efe6e2'), fuji: w => card({ kind: 'photo', img: I('fuji'), when: w }),
    words: w => card({ kind: 'text', text: 'Let’s take the long way home.', when: w }), swatch: (w, c = '#f0553a') => card({ kind: 'colour', hex: c, when: w }),
    term: w => card({ kind: 'code', text: 'git push origin main', label: 'Shell', when: w }), page: w => card({ kind: 'link', text: 'Cosmic Cliffs in Carina', site: 'science.nasa.gov', when: w }),
    key: w => card({ kind: 'secret', when: w }), ticket: w => card({ kind: 'file', text: 'Boarding pass.pdf', when: w }),
    vector: w => { const c = card({ kind: 'photo', img: '', label: 'SVG', src: 'pic', when: w }); c.querySelector('img').replaceWith(html('<svg class="vm" viewBox="90 85 108 114"><use href="#mark"/></svg>')); c.classList.add('vec'); return c; },
  };
  const cut = (n, w, bg) => { const c = card({ kind: 'photo', img: I(n), when: w }); c.classList.add('cut'); c.style.background = bg; return c; };
  return { make, cards, img: I };
})();
