// design(key,name,make): make(card) returns the inside of one 172 x 134 card.
const DESIGNS=[];window.design=(key,name,make)=>DESIGNS.push({key,name,make});
const ACT='<div class="act" aria-hidden="true"><span><svg viewBox="0 0 12 12"><path d="M2 3.2h8M4.6 3V1.8h2.8V3M3 3.4l.5 6.8h5L9 3.4"/></svg></span><span><svg viewBox="0 0 12 12"><path d="M1 6s1.8-3.4 5-3.4S11 6 11 6 9.2 9.4 6 9.4 1 6 1 6z"/><circle cx="6" cy="6" r="1.3"/></svg></span><span><svg viewBox="0 0 12 12"><path d="M6 1.3l1.45 3 3.3.45-2.4 2.3.6 3.25L6 8.75l-2.95 1.55.6-3.25-2.4-2.3 3.3-.45z"/></svg></span></div>';
window.IMG='shared/img/';
addEventListener('DOMContentLoaded',()=>{
  const row=document.getElementById('row'),grid=document.getElementById('grid'),pick=document.getElementById('pick'),root=document.documentElement;
  const fill=(el,D)=>{const on=[...el.children].findIndex(b=>b.classList.contains('on'));el.replaceChildren(...CARDS.map((d,i)=>{const b=document.createElement('button');b.type='button';b.className=`card d-${D.key} k-${d.kind}${d.star?' starred':''}${i==on?' on':''}`;b.innerHTML=D.make(d,i)+ACT;b.onclick=()=>{const w=b.classList.contains('on');el.querySelectorAll('.on').forEach(n=>n.classList.remove('on'));b.classList.toggle('on',!w)};return b}))};
  const show=k=>{const D=DESIGNS.find(d=>d.key==k)||DESIGNS[0],x=row.scrollLeft;fill(row,D);fill(grid,D);row.scrollLeft=x;pick.querySelectorAll('[data-k]').forEach(b=>b.setAttribute('aria-pressed',b.dataset.k==D.key));try{history.replaceState(null,'','#'+D.key)}catch(e){}};
  pick.innerHTML=DESIGNS.map(d=>`<button type="button" data-k="${d.key}">${d.name}</button>`).join('')+'<i></i><button type="button" id="theme">Light</button>';
  pick.onclick=e=>{const b=e.target.closest('button');if(!b)return;if(b.id=='theme')b.textContent=root.classList.toggle('light')?'Dark':'Light';else show(b.dataset.k)};
  row.addEventListener('wheel',e=>{if(e.shiftKey||Math.abs(e.deltaX)>=Math.abs(e.deltaY))return;const m=row.scrollWidth-row.clientWidth,n=row.scrollLeft+e.deltaY;if(e.deltaY>0?row.scrollLeft<m-1:row.scrollLeft>0){row.scrollLeft=n;e.preventDefault()}},{passive:false});
  show(location.hash.slice(1));addEventListener('hashchange',()=>show(location.hash.slice(1)));
});
