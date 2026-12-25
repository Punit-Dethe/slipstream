(()=>{
const N=n=>+n.toFixed(2),esc=s=>s.replace(/&/g,'&amp;').replace(/</g,'&lt;');
const rnd=s=>{let h=2166136261;for(const c of s)h=Math.imul(h^c.charCodeAt(0),16777619);return()=>{h^=h<<13;h^=h>>>17;h^=h<<5;return(h>>>0)/4294967296}};
const p=(d,f,x='')=>`<path d="${d}" fill="${f}" ${x}/>`,l=(d,c,w=1,x='')=>`<path d="${d}" fill="none" stroke="${c}" stroke-width="${w}" ${x}/>`;
const all='M0 0H172V134H0z';
const hole=(x,y,r)=>`<circle cx="${N(x)}" cy="${N(y)}" r="${r}" fill="var(--panel)"/>`;
const STAR='<svg viewBox="0 0 12 12"><path d="M6 .7l1.65 3.4 3.75.5-2.750 2.600.7 3.700L6 9.100l-3.350 1.800.7-3.700L.6 4.600l3.750-.5z"/></svg>';
const W=(s,c='')=>`<div class="w ${c}">${s}</div>`;

// --- the seven papers
const sheet=(extra='',plain)=>p(all,'#f4f1e8')+extra+(plain?'':p('M172 106L144 134H172z','var(--panel)')+p('M144 134c2-9 1-17-2-25c9 3 18 1 30-3z','#cfc8b7')+l('M142 109c9 3 18 1 30-3','#00000022',.8));
const print=()=>{let a=p(all,'#eef2ea'),b='';for(let i=0;i<4;i++)b+=`M0 ${12+i*32}h172v16H0z`;a+=p(b,'#bfdcc3');for(let i=0;i<9;i++)a+=hole(165.500,9+i*14.5,2.700);return a+l('M158.500 0V134','#00000030',1)};
const postcard=site=>{
  const r=rnd(site),S=[['#f1dfb6','#d8663c','#5f8f8b','#1d4a4f'],['#f0c27e','#b03a26','#b87a3f','#5a3424'],['#dfe9ec','#e8a92f','#4f7da0','#1f3c5a'],['#ecd3cd','#c7503f','#85648a','#3a305c']][Math.floor(r()*4)];
  const X=117,Y=74,w=43,h=49;let st=`M${X} ${Y}`;const bite=(dx,dy)=>`l${N(dx*.22)} ${N(dy*.22)}a1.600 1.600 0 0 0 ${N(dx*.56)} ${N(dy*.56)}l${N(dx*.22)} ${N(dy*.22)}`;
  st+=bite(w/7,0).repeat(7)+bite(0,h/8).repeat(8)+bite(-w/7,0).repeat(7)+bite(0,-h/8).repeat(8)+'z';
  const x=X+4,y=Y+4,a=w-8,b=h-8,hill=(base,amp,k)=>{let d=`M${x} ${y+b}`;for(let i=0;i<=8;i++)d+=`L${N(x+a*i/8)} ${N(y+b*base-amp*Math.abs(Math.sin(k+i*.5)))}`;return d+`L${x+a} ${y+b}z`};
  return p(all,'#a8c9de')+`<g class="mv">${p(st,'#00000030','transform="translate(.5 1.2)"')+p(st,'#fdfcf7')+p(`M${x} ${y}h${a}v${b}h${-a}z`,S[0])}<circle cx="${N(x+a*(.3+r()*.4))}" cy="${y+12}" r="6" fill="${S[1]}"/>${p(hill(.72,15,r()*6),S[2])+p(hill(.98,14,r()*6),S[3])}</g>`+`<g opacity=".620"><circle cx="107" cy="88" r="10.500" fill="none" stroke="#20405a" stroke-width="1.200"/><circle cx="107" cy="88" r="6.500" fill="none" stroke="#20405a" stroke-width=".800"/>${l('M118 83c5-3 8 3 12.500 0s8 3 12.500 0M118 88c5-3 8 3 12.500 0s8 3 12.500 0M118 93c5-3 8 3 12.500 0s8 3 12.500 0','#20405a',1.200)}</g>`;
};
const INK={PDF:'#b32d1e',XLSX:'#1d6844',CSV:'#1d6844',DOCX:'#254f94',PPTX:'#b4501a',ZIP:'#4a3323'};
const folder=ext=>{const c=INK[ext]||'#37322c',w=Math.max(44,ext.length*12.500+14),x=160-w;
  return p(all,'#e3bd78')+p('M0 74H88c7 0 8-8 15-8H172V134H0z','#d5ab61')+l('M0 74H88c7 0 8-8 15-8H172','#8a6425',1,'opacity=".55"')+(ext=='ZIP'?l('M0 101.600H172M138.800 66V134','#00000030',2.600)+l('M0 100.500H172M138 66V134','#f3e8cf',2.200):'')+
  `<g class="mv"><rect x="${x}" y="85" width="${w}" height="31" rx="4" fill="#f6efdd"/><rect x="${x+2.500}" y="87.500" width="${w-5}" height="26" rx="2.500" fill="none" stroke="${c}" stroke-width="1.400"/><text x="${x+w/2}" y="107.200" text-anchor="middle" font-family="Hanken" font-weight="800" font-size="18" letter-spacing=".2" fill="${c}">${ext}</text></g>`};
const tape=()=>{const reel=x=>`<g><circle cx="${x}" cy="91" r="9" fill="none" stroke="#f3efe4" stroke-width="3.200"/>${l([0,60,120].map(a=>{const c=Math.cos(a*Math.PI/180),s=Math.sin(a*Math.PI/180);return`M${N(x-7.500*c)} ${N(91-7.500*s)}L${N(x-4*c)} ${N(91-4*s)}M${N(x+7.500*c)} ${N(91+7.500*s)}L${N(x+4*c)} ${N(91+4*s)}`}).join(''),'#f3efe4',2)}</g>`;
  return p(all,'#32588b')+p('M10 7H162a4 4 0 0 1 4 4V61H6V11a4 4 0 0 1 4-4z','#f4f1e8')+p('M6 57H166v5H6z','#d2623a')+`<rect x="84" y="75" width="76" height="32" rx="16" fill="#14202f"/>`+p('M116 79a24 24 0 0 1 0 24H128a24 24 0 0 1 0-24z','#6b4e3a')+reel(101)+reel(143)};
const envelope=()=>p(all,'#76273a')+p('M0 134L118 88H160L172 100V134z','#00000026')+p('M0 0H172V74L149 92a10 10 0 0 1-12 1L0 50z','#00000030','transform="translate(0 2.500)"')+p('M0 0H172V74L149 92a10 10 0 0 1-12 1L0 50z','#8a3247')+
  `<g class="mv">${p('M143 71c8-1 13 3 17 8c5 5 5 12 1 18c-3 7-9 11-17 10c-8 1-14-3-18-9c-3-6-3-13 1-18c4-6 9-9 16-9z','#00000045','transform="translate(.5 2)"')+p('M143 71c8-1 13 3 17 8c5 5 5 12 1 18c-3 7-9 11-17 10c-8 1-14-3-18-9c-3-6-3-13 1-18c4-6 9-9 16-9z','#d9a03c')}<circle cx="143.500" cy="89" r="12.500" fill="#b97f26"/>${l('M136.500 89a3.500 3.500 0 1 1 0 .1M140.200 89H151M148 89v3.600M151 89v3.200','#fff0c9',2.100,'stroke-linecap="round" stroke-linejoin="round"')}</g>`;
const paint=hex=>{const r=rnd(hex);let d='',hi='';
  // three passes of a flat brush, every bristle a round-ended line of its own length
  for(let k=0;k<3;k++){const y0=45+k*31,far=150+r()*9,bow=(r()-.5)*3;for(let i=0;i<10;i++){const y=y0+i*3.400,e=Math.abs(i-4.500),x2=far-e*e*.550-r()*15+(r()<.25?9:0),q=x=>`M${N(x)} ${N(y)}Q80 ${N(y+bow)} ${N(x2-(x>0?14:0))} ${N(y)}`;d+=q(-6);if(k<2&&(i==3||i==7))hi+=q(70+r()*35)}}
  return p(all,'#f4f1e8')+l(d,hex,5,'stroke-linecap="round"')+l(hi,'#fff',.900,'opacity=".18" stroke-linecap="round"')};
const dark=h=>{const v=[1,3,5].map(i=>parseInt(h.substr(i,2),16)/255).map(c=>c<=.03928?c/12.92:((c+.055)/1.055)**2.4);return .2126*v[0]+.7152*v[1]+.0722*v[2]<.25};

const make=night=>d=>{
  let art,words='',foot=d.app,css='';
  switch(d.kind){
    case'text':art=sheet();words=W(d.when?esc(d.text).replace(d.when,`<em>${d.when.replace(' pm','\u00a0pm')}</em>`):esc(d.text),d.text.length>52?'long':'say');break;
    case'list':{let g='';for(let i=0;i<5;i++)g+=`M0 ${27+i*15.500}H172`;art=sheet(l(g,'#4f7fae3d')+l('M8.500 0V134','#c0483a80'));words=W(d.items.map(esc).join('<br>'),'long items');break}
    case'number':art=sheet();words=W(esc(d.text),'big');break;
    case'address':art=sheet();words=W(esc(d.text).replace(', ',',<br>'),'say');break;
    case'code':case'command':art=print();words=W(esc(d.code),d.kind=='command'?'code cmd':'code');foot=d.lang;break;
    case'link':art=postcard(d.site);words=W(esc(d.title));foot=d.site.replace(/^(www|en)\./,'');break;
    case'colour':art=paint(d.hex);words=W(d.hex,'hex');css=`color:${dark(d.hex)?'#fff':'#1c1b19'}`;break;
    case'audio':art=tape();words=W(esc(d.name));foot=d.size;break;
    case'secret':art=envelope();words=W(esc(d.name));foot=`${d.left} left`;break;
    case'image':art=`<image href="${IMG+d.src}" width="172" height="134" preserveAspectRatio="xMidYMid slice"/><linearGradient id="shade" x2="0" y2="1"><stop stop-opacity="0"/><stop offset="1" stop-opacity=".550"/></linearGradient><path d="M0 90H172V134H0z" fill="url(#shade)"/>`;foot=d.size;break;
    default:art=folder(d.ext);words=W(esc(d.name));foot=d.size;
  }
  if(night)art=swap(art,DARK[d.kind]||(d.kind=='image'?{}:FILE));
  return`<svg viewBox="0 0 172 134" aria-hidden="true">${art}${d.kind=='image'?'':`<path class="dim" d="${all}"/>`}<rect class="edge" x=".5" y=".5" width="171" height="133" rx="10.500"/></svg>${words}<div class="f" style="${css}">${d.star?STAR:''}<b>${esc(foot)}</b><i>${d.kind=='secret'?'':d.age}</i></div>`;
};
// dark papers: the same drawing with other stock
const swap=(a,m)=>{for(const k in m)a=a.split(k).join(m[k]);return a};
const FILE={'#e3bd78':'#4b3719','#d5ab61':'#604620','#8a6425':'#a9854a'};
const DARK={text:{'#f4f1e8':'#25262a','#cfc8b7':'#5a5b61','#00000022':'#00000055'},code:{'#eef2ea':'#15201a','#bfdcc3':'#22382a','#00000030':'#ffffff26'},link:{'#a8c9de':'#1d3f55','#20405a':'#b5d6ea'},colour:{'#f4f1e8':'#25262a'},audio:{'#32588b':'#1a3354','#f4f1e8':'#28497a','#14202f':'#0c1522'},secret:{'#76273a':'#41121e','#8a3247':'#581b2b'}};
DARK.number=DARK.address=DARK.text;DARK.list={...DARK.text,'#4f7fae3d':'#9cc4ee2e','#c0483a80':'#e0685a90'};DARK.command=DARK.code;
design('desk','Paper',make(false));
design('night','Dark paper',make(true));
})();
