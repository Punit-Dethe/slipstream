const CODE='.note {\n  rotate: -1deg;\n  padding: 2rem;\n}';
const CARDS=[
  {k:'words',t:'Gate code is on the fridge.',l:'Text',age:'now'},
  {k:'file',fam:'archive',t:'Photos from Lisbon.zip',l:'1.2 GB',age:'2m'},
  {k:'link',t:'How glaciers carve a valley',site:'nps.gov',l:'nps.gov',age:'4m'},
  {k:'words',t:'Meeting moved to Thursday, 3 pm, same room.',l:'Text',age:'6m',star:1},
  {k:'color',t:'#E2B890',l:'#E2B890',age:'9m'},
  {k:'command',t:'git push origin main',l:'Command',age:'12m'},
  {k:'photo',t:'Cosmic Cliffs in the Carina Nebula',src:'../shared/img/carina.webp',l:'Image',age:'15m'},
  {k:'words',t:'The light in the hallway only works if you leave the kitchen door open, which nobody has ever been able to explain, and by now we would miss it.',l:'Text',age:'21m'},
  {k:'file',fam:'pdf',t:'Boarding pass.pdf',l:'212 KB',age:'26m',star:1},
  {k:'secret',t:'API key',l:'Deletes in 26 min',age:'4m'},
  {k:'number',t:'48 291 077',l:'Text',age:'31m'},
  {k:'color',t:'#2F6FD6',l:'#2F6FD6',age:'40m'},
  {k:'list',t:'Eggs / Lemons / Sourdough / The good butter / Something green',l:'Text',age:'52m'},
  {k:'file',fam:'audio',t:'Voice memo 12.m4a',l:'3:41',age:'1h'},
  {k:'code',t:CODE,l:'CSS',age:'1h'},
  {k:'link',t:'Sourdough, the slow way',site:'kingarthurbaking.com',l:'kingarthurbaking.com',age:'2h'},
  {k:'address',t:'Kanalstraat 14, 3531 CJ Utrecht',l:'Address',age:'3h'},
  {k:'file',fam:'sheet',t:'Budget 2026.xlsx',l:'48 KB',age:'5h'},
  {k:'secret',t:'Credit card',l:'Deletes in 9 min',age:'1m'},
  {k:'color',t:'#1C3B34',l:'#1C3B34',age:'1d'}];
const $=s=>document.querySelector(s),lane=$('#lane'),wall=$('#wall'),view=$('#view');
function make(c){const v=draw(c),e=document.createElement('div');
  e.className=`card ${v.cls} ${v.imp||''}${c.star?' starred':''}`;e.tabIndex=0;e.setAttribute('role','option');e.setAttribute('aria-selected','false');
  e.setAttribute('aria-label',`${c.k==='secret'?'Secret, ':''}${c.t}, ${c.l}, ${c.age}`);e.style.cssText=`--bg:${v.bg};--fg:${v.fg}`;
  e.innerHTML=`<div class="art">${v.img?`<img src="${v.img}" alt="">`:`<svg viewBox="0 0 172 134" aria-hidden="true">${v.svg}</svg>`}</div><div class="imp"><span>${c.l}</span><span class="age"><i class="star" style="font-style:normal">*</i>${c.age}</span></div><div class="act"><button data-a="view">View</button><button data-a="star">${c.star?'Unstar':'Star'}</button><button data-a="del">Delete</button></div>`;
  e.card=c;return e}
function open(c){view.replaceChildren(make(c));view.showModal()}
function pick(e){const on=e.getAttribute('aria-selected')==='true';document.querySelectorAll('.card[aria-selected=true]').forEach(x=>x.setAttribute('aria-selected','false'));e.setAttribute('aria-selected',String(!on))}
document.addEventListener('click',ev=>{if(view.open){view.close();return}const e=ev.target.closest('.card');if(!e)return;const a=ev.target.closest('[data-a]')?.dataset.a;
  if(!a)return pick(e);
  if(a==='view')open(e.card);
  if(a==='star'){e.card.star=!e.card.star;document.querySelectorAll('.card').forEach(x=>{if(x.card===e.card){x.classList.toggle('starred',e.card.star);x.querySelector('[data-a=star]').textContent=e.card.star?'Unstar':'Star'}})}
  if(a==='del')e.parentNode.remove()});
document.addEventListener('keydown',ev=>{const e=ev.target.closest?.('.lane .card, .wall .card');if(!e||ev.target!==e)return;
  if(ev.key==='Enter'){ev.preventDefault();pick(e)}if(ev.key===' '){ev.preventDefault();open(e.card)}
  const s={ArrowRight:'nextElementSibling',ArrowLeft:'previousElementSibling'}[ev.key];if(s){let n=e.parentNode[s];while(n?.hidden)n=n[s];if(n){ev.preventDefault();n.firstChild.focus({preventScroll:true});n.scrollIntoView({block:'nearest',inline:'center',behavior:'smooth'})}}});
lane.addEventListener('wheel',e=>{if(Math.abs(e.deltaY)>Math.abs(e.deltaX)){const at=lane.scrollLeft,end=lane.scrollWidth-lane.clientWidth;if((e.deltaY>0&&at<end-1)||(e.deltaY<0&&at>0)){e.preventDefault();lane.scrollLeft+=e.deltaY}}},{passive:false});
$('#find').addEventListener('input',e=>{const q=e.target.value.trim().toLowerCase();for(const li of lane.children){const c=li.firstChild.card;li.hidden=!!q&&!`${c.t} ${c.l} ${c.k}`.toLowerCase().includes(q)}});
function theme(t){document.documentElement.dataset.theme=t;document.querySelectorAll('[data-t]').forEach(b=>b.setAttribute('aria-pressed',String(b.dataset.t===t)));try{localStorage.setItem('type-theme',t)}catch{}}
document.querySelectorAll('[data-t]').forEach(b=>b.onclick=()=>theme(b.dataset.t));
let t0='dark';try{t0=localStorage.getItem('type-theme')||t0}catch{}theme(t0);

/* wall: l = 6 columns by 2 rows, m = 4 columns, otherwise 3 */
const SIZE='l,,,,,m,m,m,,,l,,,m,m,m,,,,'.split(',');
Promise.all(['800 20px Hanken','500 20px Cascadia','italic 500 20px Newsreader'].map(f=>document.fonts.load(f))).then(()=>{
  CARDS.forEach((c,i)=>{const li=document.createElement('li');li.role='presentation';li.append(make(c));lane.append(li);const d=document.createElement('div');d.className='cellw '+(SIZE[i]||'');d.append(make(c));wall.append(d)})});
