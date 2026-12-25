/* Type: every card is a small printed sheet, and the content decides how it is set.
   All drawing happens in the app's own 172 x 134 units, one absolutely placed line at a time. */
const W=172,H=134,M=11,FULL=W-2*M;
const SANS="Hanken",MONO="Cascadia",SERIF="Newsreader";

/* ---------- measuring ---------- */
const cx=document.createElement('canvas').getContext('2d'),memo=new Map();
function ink(s,face,wt,ls){            // widths and ink height of a line, per 1px of size
  const k=face+wt+ls+s;if(memo.has(k))return memo.get(k);
  cx.font=`${face===SERIF?'italic ':''}${wt} 200px ${face}`;cx.letterSpacing='0px';
  const m=cx.measureText(s),r={w:(m.actualBoundingBoxLeft+m.actualBoundingBoxRight)/200+ls*(s.length-1),l:-m.actualBoundingBoxLeft/200,a:m.actualBoundingBoxAscent/200,d:Math.max(0,m.actualBoundingBoxDescent/200)};
  memo.set(k,r);return r}
const heavy=s=>s>=17?820:s>=13.5?700:600;                 // small lines need air, large ones weight
const track=s=>s>=26?-.045:s>=17?-.035:s>=13.5?-.02:-.005;
function toMeasure(s,w,face=SANS,max=99){                 // the size at which a line exactly fills the measure
  let z=24;for(let i=0;i<4;i++){const wt=face===SANS?heavy(z):600,ls=face===SANS?track(z):-.03;z=Math.min(max,w/ink(s,face,wt,ls).w)}
  const wt=face===SANS?heavy(z):600,ls=face===SANS?track(z):-.03,m=ink(s,face,wt,ls);
  return {s,z,wt,ls,face,a:m.a*z,d:m.d*z,x:-m.l*z,w:m.w*z}}

/* Every line fills the measure. Which words share a line is what we choose. */
const SMALL=/^(a|an|the|to|of|in|on|is|it|if|and|or|at|by|for|we|as|be|which)$/i;
const HOLD=/(\d) (?=(?:[ap]m|jan|feb|mar|apr|may|jun|jul|aug|sep|oct|nov|dec|km|kg|min|h|€)\w*\b)/gi;     // "3 pm" stays together
const split=t=>t.trim().replace(/\s+/g,' ').replace(HOLD,'$1\u00a0').split(' ');
function broadside(text,w,h,{face=SANS,gap=4,max=72,tail=''}={}){
  let words=split(text),cut=false;
  const pack=ls=>ls.reduce((t,l)=>t+l.a+l.d,0)+gap*(ls.length-1);
  if(words.length<=11){
    let best,score=-1e9;const n=words.length;
    for(let b=0;b<1<<(n-1);b++){
      const ls=[[words[0]]];for(let i=1;i<n;i++)b>>(i-1)&1?ls.push([words[i]]):ls[ls.length-1].push(words[i]);
      const T=ls.map((x,i)=>x.join(' ')+(i===ls.length-1?tail:''));
      let L=T.map(x=>toMeasure(x,w,face,max)),t=pack(L),cap=Math.max(...L.map(l=>l.z));
      if(t>h*1.35)continue;while(t>h&&cap>14){cap*=.97;L=T.map(x=>toMeasure(x,w,face,cap));t=pack(L)}   // too tall: only the loudest lines give way
      const lo=Math.min(...L.map(l=>l.z));if(t>h||lo<12)continue;
      let v=t-L.reduce((a,l)=>a+1-l.w/w,0)*30-ls.filter(x=>SMALL.test(x[x.length-1])&&x!==ls[ls.length-1]).length*5-ls.filter(x=>x.length===1&&SMALL.test(x[0])).length*60-Math.pow(Math.max(...L.map(l=>l.z))/lo,1.5)*(face===MONO?9:4)-(lo<15?(15-lo)*6:0);
      if(v>score){score=v;best=L}}
    if(best)return best;
    if(n===1){let l=toMeasure(words[0]+tail,w,face,max);if(l.a+l.d>h){const k=h/(l.a+l.d);l=toMeasure(l.s,w,face,l.z*k)}return[l]}}
  /* long: starts loud, ends as a column */
  if(words.length>60){words=words.slice(0,60);cut=true}
  for(;words.length>3;words.pop(),cut=true){
    const T=cut?[...words.slice(0,-1),words[words.length-1].replace(/[,.;:]$/,'')+'\u2026']:words,n=T.length;let win,ws=1e9;
    for(let K=3;K<=9;K++){
      const goal=k=>Math.max(12.1,31*Math.pow(.66,k));
      const D=Array.from({length:K+1},()=>Array(n+1).fill(null));D[0][0]={c:0,L:[]};
      for(let k=0;k<K;k++)for(let i=0;i<n;i++)if(D[k][i])for(let j=i+1;j<=Math.min(n,i+9);j++){
        const l=toMeasure(T.slice(i,j).join(' '),w,face,max);if(l.z<11.5)break;
        const e=Math.log(l.z/goal(k)),c=D[k][i].c+e*e*(k<3?1:3)+(SMALL.test(T[j-1])&&k<2?.02:0);
        if(!D[k+1][j]||c<D[k+1][j].c)D[k+1][j]={c,L:[...D[k][i].L,l]}}
      const r=D[K][n];if(r){r.gap=gap;let t=r.L.reduce((t,l)=>t+l.a+l.d,0);const g=(h-t)/(K-1);if(g>=1.6&&r.c+(g>5?1:0)<ws){ws=r.c+(g>5?1:0);win=r.L}}}
    if(win)return win}
  return [toMeasure(words.join(' '),w,face,20)]}
function stack(L,y,h,maxGap=9){                            // place by ink, not by line height
  const t=L.reduce((a,l)=>a+l.a+l.d,0),g=L.length>1?Math.min(maxGap,(h-t)/(L.length-1)):0;
  if(L.length===1)y+=h-t;                                  // one line stands on the ground
  for(const l of L){l.y=y+l.a;y+=l.a+l.d+g}return L}

/* ---------- drawing ---------- */
const esc=s=>s.replace(/&/g,'&amp;').replace(/</g,'&lt;'),n2=v=>+v.toFixed(2);
const line=(l,x=M,fill='',body)=>`<text x="${n2(x+(l.x||0))}" y="${n2(l.y)}" font-family="${l.face||SANS}" font-size="${n2(l.z)}" font-weight="${l.wt}" letter-spacing="${n2(l.ls*l.z)}"${l.face===SERIF?' font-style="italic"':''}${fill?` fill="${fill}"`:''}${l.o||''}>${body||esc(l.s)}</text>`;
const rect=(x,y,w,h,f,c='')=>`<rect x="${n2(x)}" y="${n2(y)}" width="${n2(w)}" height="${n2(h)}" fill="${f}"${c?` class="${c}"`:''}/>`;
const wrap=(s,w,z,wt,ls)=>{const o=[''];for(const p of s.split(/\s+/)){const t=(o[o.length-1]+' '+p).trim();if(o[o.length-1]&&ink(t,SANS,wt,ls).w*z>w)o.push(p);else o[o.length-1]=t}return o};
function title(s,x,y,w,{z=17,min=12.5,rows=2,wt=680,ls=-.02,lead=1.12}={}){  // a name or headline: as large as its rows allow
  let L;for(;;z-=.5){L=wrap(s,w,z,wt,ls);if((L.length<=rows&&L.every(t=>ink(t,SANS,wt,ls).w*z<=w))||z<=min)break}
  if(L.length>rows){L=L.slice(0,rows);L[rows-1]=L[rows-1].replace(/[\s,.]+$/,'')+'\u2026'}
  return L.map((t,i)=>{while(ink(t,SANS,wt,ls).w*z>w&&t.length>2)t=t.replace(/.?\u2026?$/,'').slice(0,-1)+'\u2026';return{s:t,z,wt,ls,face:SANS,x:0,y:y+z*.74+i*z*lead,w:ink(t,SANS,wt,ls).w*z}})}

const WHEN=/\b((?:mon|tues|wednes|thurs|fri|satur|sun)day|today|tomorrow|tonight|noon|midnight|\d{1,2}[:.]\d{2}(?:\s?[ap]m)?|\d{1,2}\s?[ap]m|\d{1,2}\s(?:jan|feb|mar|apr|may|jun|jul|aug|sep|oct|nov|dec)\w*)\b/gi;
function spots(text,lines){                              // days, dates and hours, found before the lines are broken
  const on=[],W0=split(text),flat=W0.join(' ');let p=0;const at=W0.map(w=>{const q=p;p+=w.length+1;return q});
  for(const m of flat.matchAll(WHEN))W0.forEach((w,i)=>{if(at[i]<m.index+m[0].length&&at[i]+w.length>m.index)on[i]=1});
  let i=0;return lines.map(l=>{const o=l.s.split(' ').map(w=>{const k=on[i++],m=w.match(/^(.*?)([,.;:!?]*)$/);return[k,m[1],m[2]]});
    return o.map(([k,a,b],j)=>(k?'<tspan class="spot">'+esc(a)+'</tspan>':esc(a))+esc(b)+(j<o.length-1?' ':'')).join('')})}

/* ---------- the voices: each returns {svg, bg, fg, imp} ---------- */
const paper={bg:'var(--paper)',fg:'var(--press)'};
const V={
  words(c){const L=stack(broadside(c.t,FULL,97,{gap:3}),M-1,97,40);
    const S=spots(c.t,L);return{...paper,cls:'v-words',svg:L.map((l,i)=>line(l,M,'',S[i])).join('')}},
  number(c){const g=c.t.trim().split(/\s+/);let best;
    for(let k=1;k<=Math.min(4,g.length);k++){const per=Math.ceil(g.length/k),rows=[];for(let i=0;i<g.length;i+=per)rows.push(g.slice(i,i+per).join(' '));
      const full=rows.length>1,h=full?H-2*M:92,gap=7,mw=Math.max(...rows.map(r=>ink(r,SANS,840,-.035).w)),a=ink('0',SANS,840,0).a;
      const z=Math.min((full?FULL-34:FULL)/mw,(h-gap*(rows.length-1))/rows.length/a);if(!best||z>best.z)best={z,rows,a:a*z,full,h}}
    const {z,rows,a,full,h}=best,gap=rows.length>1?(h-a*rows.length)/(rows.length-1):0;
    return{...paper,cls:'v-number',imp:full?'side':'',svg:rows.map((s,i)=>line({s,z,wt:840,ls:-.035,x:-ink(s,SANS,840,-.035).l*z,y:M+a+i*(a+gap)+(full?0:(h-a)/2)})).join('')}},
  list(c){const it=c.t.split(/\s*[\/\n]\s*/),max=6,more=it.length>max,rows=more?it.slice(0,max-1):it,n=rows.length+(more?1:0),h=99,p=h/n;if(more)rows.push('+ '+(it.length-max+1));
    const mw=Math.max(...rows.map(r=>ink(r,SANS,760,-.035).w)),z=Math.max(11.5,Math.min(FULL/mw,p*1.02,30));
    return{...paper,cls:'v-list',svg:rows.map((s,i)=>{const m=ink(s,SANS,760,-.035),w=m.w*z,y=M+i*p+z*.72,right=i%2,x=right?W-M-w:M,free=FULL-w-7;
      return line({s,z,wt:760,ls:-.035,x:-m.l*z,y},x)+(free>6?rect(right?0:x+w+7,y-z*.27,free+M,2,'currentColor','rule'):'')}).join('')}},
  address(c){const m=c.t.match(/^(.+?),\s*([A-Z\d][\w -]*\d[\w]*(?:\s[A-Z]{2})?)\s+([^\d,]+)$/),P=m?[m[1],m[2],m[3]]:c.t.split(/,\s*/).slice(0,4);
    const ls=-.02,wt=520,st=13,e=P.length-1,k=P.map((_,i)=>i===e?Math.max(1,Math.min(2,.95*ink(P[0],SERIF,wt,ls).w/ink(P[e],SERIF,wt,ls).w)):1);let z=34;while(z>12&&(22+P.reduce((t,_,i)=>t+z*k[i]*.74+5,0)>H-M||P.some((s,i)=>i*st+ink(s,SERIF,wt,ls).w*z*k[i]>FULL)))z-=.5;
    let y=H-M-7;const out=[];for(let i=P.length-1;i>=0;i--){const q=z*k[i],w=ink(P[i],SERIF,wt,ls).w*q,x=i===P.length-1?W-M-w:M+i*st;
      if(i===P.length-1)out.push(rect(x,y+6,W-x,1.6,'currentColor','rule'));
      out.push(line({s:P[i],z:q,wt,ls,face:SERIF,y},x));y-=(i?z*k[i]*.74+7:0)}
    return{...paper,cls:'v-address',imp:'top',svg:out.join('')}},
  code(c){const L=c.t.split('\n').slice(0,8),n=L.length+1,r=H/n,mx=Math.max(...L.map(s=>s.length)),z=Math.max(11.5,Math.min(FULL/mx/.586,r*.72));
    const set=s=>esc(s).replace(/(\/\/.*|:\s*[^;]+|(["'`]).*?\2|\b(?:const|let|return|function|if|else|for|await|async|import|from|def|fn)\b|^[.#@]?[\w-]+(?=\s*\{))/g,'<tspan font-weight="700">$1</tspan>');
    return{...paper,cls:'v-code',svg:bars(Array(n).fill(r))+L.map((s,i)=>`<text x="${M}" y="${n2(r*i+r/2+z*.34)}" font-family="${MONO}" font-size="${n2(z)}" font-weight="350" xml:space="preserve">${set(s)}</text>`).join('')}},
  command(c){const L=broadside(c.t,FULL,88,{face:MONO,gap:7,max:62,tail:'\u2588'}),t=L.reduce((a,l)=>a+l.a+l.d,0),foot=26,g=(H-foot-t)/L.length;let y=0;const hs=[];
    const s=L.map((l,i)=>{l.y=y+g/2+l.a;const h=l.a+l.d+g;y+=h;hs.push(h);const last=i===L.length-1;return line(l,M,'',last?esc(l.s.slice(0,-1))+'<tspan class="cursor">\u2588</tspan>':esc(l.s))}).join('');
    return{...paper,cls:'v-code',svg:bars([...hs,foot])+s}},
  link(c){const host=c.site.replace(/^www\./,''),name=host.split('.').slice(0,-1).pop(),m=ink(name,SANS,840,-.06);
    const T=title(c.t,M,31,FULL,{z:18,rows:2,wt:640});
    const y=H-(m.d>.05?10:M),z=Math.max(48,Math.min(104,(W-M-6)/m.w,(y-T[T.length-1].y-9)/m.a)),over=Math.max(0,m.w*z-FULL);
    return{bg:'var(--link)',fg:'#fff',cls:'v-link',imp:'top',svg:`<g class="site" style="--over:${n2(-over)}px;--t:${n2(.28+over/420)}s">${line({s:name,z,wt:840,ls:-.06,x:-m.l*z,y},M-1,'var(--link-ink)')}</g>`+T.map(l=>line(l)+rect(M,l.y+2.6,l.w,1,'#fff','under')).join('')}},
  color(c){const h=c.t.replace('#','').toUpperCase(),v=[0,2,4].map(i=>parseInt(h.substr(i,2),16)),fg=tone(v),a=ink('0',SANS,840,0).a,z=40,row=a*z,g=(98-row*3)/2;
    return{bg:'#'+h,fg,cls:'v-color',svg:v.map((n,i)=>{const s=h.substr(i*2,2),m=ink(s,SANS,840,-.03),w=m.w*z,x=M+n/255*(FULL-w);return `<g class="pair" style="--dx:${n2(M-x)}px">${line({s,z,wt:840,ls:-.03,x:-m.l*z,y:M+row+i*(row+g)},x)}</g>`}).join('')}},
  file(c){const e=c.t.match(/\.(\w+)$/)[1].toLowerCase(),name=c.t.slice(0,-e.length-1),F=FAMILY[c.fam]||FAMILY.other;
    return{bg:F.bg,fg:F.fg,cls:'v-file v-'+c.fam,imp:'top',svg:(F.set||setWord)(e,name,F)}},
  secret(c){const P=(SECRET[c.t]||SECRET.other)(),m=ink(c.t,SANS,820,-.045),z=Math.min(34,FULL/m.w),nh=ink('A',SANS,820,0).a*z,gap=5;
    const flex=(97-nh-gap*(P.length-1))/P.reduce((t,r)=>t+(r==='name'?0:r.f||1),0);let y=M;const out=[];
    for(const r of P){if(r==='name'){out.push(line({s:c.t,z,wt:820,ls:-.045,x:-m.l*z,y:y+nh}));const nx=M+m.w*z+6;if(nx<W-14)out.push(rect(nx,y,W-nx+30,nh,'currentColor','bar'));y+=nh+gap}
      else{const h=flex*(r.f||1);for(const [a,b] of r.b)out.push(rect(a,y,b,h,'currentColor','bar'));y+=h+gap}}
    return{...paper,cls:'v-secret',svg:out.join('')}},
  photo(c){return{bg:'#0b0d14',fg:'#fff',cls:'v-photo',svg:'',img:c.src}}};

function bars(hs){let y=0;return hs.map((h,i)=>{const r=i%2?'':rect(0,y,W,h,'var(--bar)');y+=h;return r}).join('')}
function lum(v){const f=v.map(x=>(x/=255)<=.04045?x/12.92:((x+.055)/1.055)**2.4);return .2126*f[0]+.7152*f[1]+.0722*f[2]}
function tone(v){const L=lum(v),dark=(L+.05)/.05>1.05/(L+.05)*1.15,to=dark?0:255;for(let k=.3;k<=1;k+=.02){const m=v.map(x=>Math.round(x+(to-x)*k)),l=lum(m);if((Math.max(l,L)+.05)/(Math.min(l,L)+.05)>=(dark?6:Math.min(7,1.05/(L+.05)-.01)))return`rgb(${m})`}return dark?'#000':'#fff'}

/* Files: the extension is the letterform, and each family sets it by its own nature. */
function setWord(e,name,F){const m=ink(e,SANS,860,-.07),y=H-(m.d>.05?8:M),z=Math.min(120,(W-M+2)/m.w,(y-45)/m.a);
  return line({s:e,z,wt:860,ls:-.07,x:-m.l*z,y},M-3,F.big)+title(name,M,27,FULL,{z:16,rows:1}).map(l=>line(l)).join('')}
function setGrid(e,name,F){const n=Math.min(5,e.length),cw=W/n,top=60,T=title(name,M,34,FULL,{z:17,rows:1});let o='';
  for(const y of [26,top])o+=rect(0,y,W,1,F.rule);for(let i=1;i<n;i++)o+=rect(cw*i,top,1,H-top,F.rule);
  const E=[...e.toUpperCase()].slice(0,n),z=Math.min(78,...E.map(s=>(cw-7)/ink(s,SANS,840,0).w));E.forEach((s,i)=>{const m=ink(s,SANS,840,0);o+=`<g class="cell">${line({s,z,wt:840,ls:0,x:-m.l*z,y:top+(H-top)/2+m.a*z/2},cw*i+(cw-m.w*z)/2,F.big)}</g>`});return o+T.map(l=>line(l)).join('')}
function setSquash(e,name,F){const E=e.toUpperCase(),m=ink(E,SANS,860,-.03),z=FULL/m.w,a=m.a*z,hs=[34,17,8,3.5],to=[8,14,18,22.500],o=[];let y=H-M,q=H-M;
  [...hs].reverse().forEach((h,i)=>{o.push(`<g class="sq" style="--y:${n2(y)}px;--s:${n2(h/a)};--y2:${n2(q)}px;--s2:${n2(to[3-i]/a)}">${line({s:E,z,wt:860,ls:-.03,x:-m.l*z,y:0},M,F.big)}</g>`);y-=h+4;q-=to[3-i]+4});
  return o.join('')+title(name,M,28,FULL,{z:16,rows:1}).map(l=>line(l)).join('')}
function setEcho(e,name,F){const m=ink(e,SANS,860,-.06),z=Math.min(92,128/m.w),n=5,o=[];
  for(let i=n-1;i>=0;i--)o.push(`<g class="echo" style="--i:${i}">${line({s:e,z,wt:860,ls:-.06,x:-m.l*z,y:H-M-i*0},M+i*12,F.echo[i])}</g>`);
  return o.join('')+title(name,M,31,FULL,{z:17,rows:1}).map(l=>line(l)).join('')}
const FAMILY={
  pdf:{bg:'#e5472e',fg:'#1c0502',big:'#fff'},doc:{bg:'#2c3f8f',fg:'#fff',big:'#b9c8ff'},text:{bg:'#cfd3d6',fg:'#15181a',big:'#15181a'},slides:{bg:'#ee7d22',fg:'#1f0d00',big:'#1f0d00'},
  sheet:{bg:'#0d7447',fg:'#fff',big:'#c6f0ce',rule:'#ffffff59',set:setGrid},
  archive:{bg:'#f1bd22',fg:'#1b1400',big:'#1b1400',set:setSquash},
  audio:{bg:'#f0a0b4',fg:'#37061a',set:setEcho,echo:['#37061a','#c04a72','#d56e8e','#e286a1','#ea95ac']},
  video:{bg:'#4c2a63',fg:'#fff',big:'#e7c4ff'},image:{bg:'#17726f',fg:'#fff',big:'#bdf0e6'},code:{bg:'#23282d',fg:'#fff',big:'#cfe0d2'},app:{bg:'#23282d',fg:'#fff',big:'#fff'},other:{bg:'#c9cdd0',fg:'#15181a',big:'#15181a'}};

/* Secrets: the shape of what is held back, never the thing itself. */
const R=(...w)=>{let x=-30;return{b:w.map(k=>{const r=[x,k];x+=k+5;return r})}};
const cells=(groups,n,w,gap,big)=>{const g=(FULL-groups*(n*w+(n-1)*gap))/(groups-1||1);return{f:.8,b:Array.from({length:groups*n},(_,i)=>[M+(i%n)*(w+gap)+Math.floor(i/n)*(n*w+(n-1)*gap+g),w])}};
const SECRET={
  'API key':()=>[R(68,150),'name',R(138,20,60),R(96,120)],
  'Credit card':()=>[R(240),'name',cells(4,4,7.3,1.3),{f:.6,b:[[M,15.9],[M+17.2,15.9],[W-M-24.5,24.5]]}],
  'Password':()=>[cells(1,9,12.3,4.6),'name',R(240)],
  'Private key':()=>[R(240),R(240),'name',R(240),R(118)],
  'Licence key':()=>[cells(5,5,4.2,1),'name',R(240)],
  other:()=>[R(90,150),'name',R(150,90),R(60,140)]};

function draw(c){const v=V[c.k](c);return v}
