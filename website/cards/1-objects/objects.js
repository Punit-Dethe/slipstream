// Every card is the thing it would be on a real desk. All of it is flat fills, simple gradients and paths,
// so the app can draw the same shapes. Holes and torn edges are part of the outline.
const N=n=>+n.toFixed(2);
const rnd=s=>{let h=2166136261;for(const c of s)h=Math.imul(h^c.charCodeAt(0),16777619);return()=>{h^=h<<13;h^=h>>>17;h^=h<<5;return(h>>>0)/4294967296}};
const rr=(x,y,w,h,r)=>`M${x+r} ${y}h${w-2*r}a${r} ${r} 0 0 1 ${r} ${r}v${h-2*r}a${r} ${r} 0 0 1 ${-r} ${r}h${-(w-2*r)}a${r} ${r} 0 0 1 ${-r} ${-r}v${-(h-2*r)}a${r} ${r} 0 0 1 ${r} ${-r}z`;
const hole=(x,y,r)=>`M${N(x-r)} ${N(y)}a${r} ${r} 0 1 0 ${2*r} 0a${r} ${r} 0 1 0 ${-2*r} 0z`;
const box=(x,y,w,h)=>`M${N(x)} ${N(y)}h${w}v${h}h${-w}z`;
const p=(d,fill,x='')=>`<path d="${d}" fill="${fill}" ${x}/>`;
const l=(d,c,w=1,x='')=>`<path d="${d}" fill="none" stroke="${c}" stroke-width="${w}" ${x}/>`;
const dash=(x1,y1,x2,y2,on,off)=>{let d='',L=Math.hypot(x2-x1,y2-y1),ux=(x2-x1)/L,uy=(y2-y1)/L;for(let a=0;a<L;a+=on+off)d+=`M${N(x1+ux*a)} ${N(y1+uy*a)}l${N(ux*on)} ${N(uy*on)}`;return d};
let uid=0;
const grad=(a,b,x2=0,y2=1)=>{const id='g'+uid++;return[`<linearGradient id="${id}" x2="${x2}" y2="${y2}"><stop stop-color="${a}"/><stop offset="1" stop-color="${b}"/></linearGradient>`,`url(#${id})`]};

const T=(s,x,y,w,css='',cls='serif')=>`<div class="t ${cls}" style="left:${x}px;top:${y}px;width:${w}px;${css}">${s}</div>`;
const F=(k,m,css='')=>`<div class="f" style="${css}"><span>${k}</span>${m.map(v=>`<i>${v}</i>`).join('')}</div>`;

// o: outline, a: art, h: words
const things={
  // a loose sheet, one corner turned up
  sheet({text,kind,age}){
    const o='M3 0H169a3 3 0 0 1 3 3V106L144 134H3a3 3 0 0 1-3-3V3a3 3 0 0 1 3-3z',[g,u]=grad('#f6f3eb','#e9e4d7'),[g2,u2]=grad('#b9b2a1','#f3efe4',1,1);
    const size=text.length<34?25:text.length<60?19:15;
    return{o,a:g+g2+p(o,u)+p('M144 134c2-9 1-17-2-25c9 3 18 1 30-3z',u2)+l('M142 109c9 3 18 1 30-3','#00000018',.7),h:T(text,14,12,146,`font-size:${size}px;line-height:${N(size*1.08)}px;font-weight:480;letter-spacing:-.015em`)+F(kind,[age])};
  },
  // the day it mentions, as a leaf of a wall calendar
  leaf({text,when,kind,age}){
    const o=rr(0,0,172,134,4)+hole(48,9,4)+hole(124,9,4),[g,u]=grad('#f7f4ec','#ebe6da');
    return{o,a:g+p(rr(2,120,168,14,3),'#cfc9bb')+p(rr(0,0,172,130,4)+hole(48,9,4)+hole(124,9,4),u,'fill-rule="evenodd"')+p('M0 34V4a4 4 0 0 1 4-4H168a4 4 0 0 1 4 4V34z'+hole(48,9,4)+hole(124,9,4),'#bf3a2b','fill-rule="evenodd"')+l('M0 34.5H172','#00000026')+l('M1 127.5H171','#0000001f'),
      h:T(when,0,16,172,'text-align:center;color:#fff4ea;font-weight:650;font-size:12.5px;line-height:14px','sans')+T(text,14,43,146,'font-size:18.5px;line-height:20px;font-weight:480;letter-spacing:-.012em')+F(kind,[age],'bottom:13px')};
  },
  // a long read, cut out of a newspaper
  clipping({text,kind,age}){
    const o='M2 3L61 0L118 2L171 1L170 52L172 101L169 133L96 131L41 134L1 132L3 78L0 40z',[g,u]=grad('#efc4a6','#e6b492');
    return{o,a:g+p(o,u)+l('M12 10.5H160','#2a1c14',1.6)+l('M12 13.5H160','#2a1c14',.5),
      h:T(`<span style="float:left;font-size:34px;line-height:26px;padding:1px 4px 0 0;font-weight:560">${text[0]}</span>${text.slice(1)}`,12,16,149,'font-size:12px;line-height:13.8px;font-weight:470;letter-spacing:-.02em')+F(kind,[age],'bottom:7px;left:12px')};
  },
  // lines, on a legal pad
  pad({items,kind,age}){
    let o='M0 5';for(let x=0;x<172;x+=8)o+=`h2.6a1.4 1.4 0 0 0 2.8 0h2.6`;o='M0 4'+'h2.6a1.4 1.4 0 0 0 2.8 0h2.6'.repeat(21)+'H172V131a3 3 0 0 1-3 3H3a3 3 0 0 1-3-3z';
    let rules='';for(let i=0;i<6;i++)rules+=`M0 ${29.5+i*17}H172`;
    const[g,u]=grad('#f3da82','#e9cc6c');
    return{o,a:g+p(o,u)+l(rules,'#5b7fa83d')+l('M22.5 4V134M25 4V134','#c0483a7a',.8),h:T(items.join('<br>'),32,13,136,'font-style:italic;font-size:15.5px;line-height:17px;font-weight:500')+F(kind,[age],'left:32px;bottom:9px')};
  },
  // a number, on a ticket
  ticket({text,kind,age}){
    const o='M5 0H124a7 7 0 0 0 14 0H167a5 5 0 0 1 5 5V129a5 5 0 0 1-5 5H138a7 7 0 0 0-14 0H5a5 5 0 0 1-5-5V5a5 5 0 0 1 5-5z',[g,u]=grad('#2a6a54','#1f5343'),c='#f0e6cc';
    return{o,a:g+p(o,u)+l(rr(6,6,113,122,2),c,.8,'opacity=".55"')+l(dash(131,12,131,122,3.4,3.4),c,1.1,'opacity=".7"'),
      h:T(text,6,45,113,`color:${c};text-align:center;font-weight:680;font-size:20.5px;line-height:24px;letter-spacing:-.02em;font-variant-numeric:tabular-nums`,'sans')+T(text,97,61,108,`color:${c};text-align:center;font-weight:600;font-size:11px;line-height:12px;transform:rotate(-90deg);opacity:.85`,'sans')+F(kind,[age],`color:${c};left:14px;bottom:14px`)};
  },
  // an address, on an airmail envelope
  airmail({text,kind,age}){
    const o=rr(0,0,172,134,4),W=7;let red='',blue='';
    const seg=(i,d)=>i%2?blue+=d:red+=d;
    for(let i=0;i<9;i++){const x=6+i*18.6;seg(i,`M${N(x)} 0h9l-4 ${W}h-9z`);seg(i+1,`M${N(x)} ${134-W}h9l-4 ${W}h-9z`)}
    for(let i=0;i<6;i++){const y=14+i*19;seg(i+1,`M0 ${y+4}l${W} -4v9l-${W} 4z`);seg(i,`M${172-W} ${y+4}l${W} -4v9l-${W} 4z`)}
    const[g,u]=grad('#f2efe7','#e4e0d4');
    return{o,a:g+p(o,u)+p(red,'#c04332')+p(blue,'#2d4f7c')+l('M18 34.5H60','#0000',0),h:T(text.replace(', ',',<br>'),19,37,140,'font-size:19px;line-height:22px;font-weight:480;letter-spacing:-.015em')+F(kind,[age],'left:19px;bottom:16px')};
  },
  // code, off the line printer
  printout({code,kind,age}){
    let holes='',bars='';for(let i=0;i<9;i++)holes+=hole(7,9.5+i*14.4,2.9)+hole(165,9.5+i*14.4,2.9);
    for(let i=0;i<4;i++)bars+=box(14,12+i*32,144,16);
    const o='M0 0H172V134H0z'+holes;
    return{o,a:p(o,'#f0f1ea','fill-rule="evenodd"')+p(bars,'#cfe2cf')+l(dash(14,1,14,134,2,2)+dash(158,1,158,134,2,2),'#0000003d',.8),
      h:T(code.replace(/&/g,'&amp;').replace(/</g,'&lt;'),20,12,140,'white-space:pre;font-size:11.5px;line-height:16px;font-weight:450;color:#1b3a2c','mono')+F(kind,[age],'left:20px;bottom:8px;color:#1b3a2c')};
  },
  // one command, on a punched card. The holes really spell it.
  punched({text,kind,age}){
    const cw=7.02,x0=13,y0=31,rh=6.55,rows=['&','-',0,1,2,3,4,5,6,7,8,9];let holes='',digits='';
    const code=c=>{const i='abcdefghi'.indexOf(c),j='jklmnopqr'.indexOf(c),k='stuvwxyz'.indexOf(c);return i>=0?[0,i+3]:j>=0?[1,j+3]:k>=0?[2,k+4]:/\d/.test(c)?[2+ +c]:c=='-'?[1]:c=='.'?[0,5,10]:c=='/'?[2,3]:[]};
    for(let c=0;c<21;c++){const on=code((text[c]||' ').toLowerCase());rows.forEach((n,r)=>{const x=x0+c*cw,y=y0+r*rh;if(on.includes(r))holes+=box(x+1.7,y,3.6,5.3);else if(r>1)digits+=`<text x="${N(x+3.5)}" y="${N(y+4.6)}">${n}</text>`})}
    const o='M13 0H168a4 4 0 0 1 4 4V130a4 4 0 0 1-4 4H4a4 4 0 0 1-4-4V15z'+holes,[g,u]=grad('#ecd9ae','#e0c993');
    return{o,a:g+p(holes,'#4a3010','opacity=".5"')+p(o,u,'fill-rule="evenodd"')+`<g font-family="Cascadia" font-size="4.6" text-anchor="middle" fill="#8a5a2a" opacity=".5">${digits}</g>`,
      h:T(text,x0,11,160,`white-space:pre;font-size:12px;line-height:14px;font-weight:600;letter-spacing:${N(cw-12*.5859)}px`,'mono')+F(kind,[age],'bottom:7px')};
  },
  // a place on the web, as a postcard. The stamp is drawn from the address.
  postcard({title,site,age}){
    const r=rnd(site),o=rr(0,0,172,134,4),[g,u]=grad('#eef0ee','#dfe3e1');
    const sets=[['#e9d9b6','#d8663c','#5f8f8b','#33605f','#1d3d42'],['#f0c98d','#b8402c','#c98a4b','#8f5a33','#4a2f24'],['#c9dbe0','#e8b23f','#6c8fa8','#3d6485','#1f3c5a'],['#e7d3d0','#c7503f','#8b6f8f','#5b4a72','#2f2a4a']],s=sets[Math.floor(r()*4)];
    const X=113,Y=11,Wd=47,H=56;let st=`M${X} ${Y}`,n=8,m=10,a=Wd/n,b=H/m;
    const bite=(dx,dy)=>`l${N(dx*.22)} ${N(dy*.22)}a1.7 1.7 0 0 0 ${N(dx*.56)} ${N(dy*.56)}l${N(dx*.22)} ${N(dy*.22)}`;
    st+=bite(a,0).repeat(n)+bite(0,b).repeat(m)+bite(-a,0).repeat(n)+bite(0,-b).repeat(m)+'z';
    const x=X+4,y=Y+4,w=Wd-8,h=H-8,hill=(base,amp)=>{const k=r()*6;let d=`M${x} ${y+h}`;for(let i=0;i<=8;i++)d+=`L${N(x+w*i/8)} ${N(y+h*base-amp*Math.abs(Math.sin(k+i*.55)))}`;return d+`L${x+w} ${y+h}z`};
    const art=p(box(x,y,w,h),s[0])+`<circle cx="${N(x+w*(.25+r()*.5))}" cy="${N(y+13)}" r="6" fill="${s[1]}"/>`+p(hill(.62,17),s[2])+p(hill(.78,13),s[3])+p(hill(.96,11),s[4]);
    const mk='#29303c',mark=`<g class="mv mark" opacity=".78"><circle cx="101" cy="76" r="14.5" fill="none" stroke="${mk}" stroke-width="1.1"/><circle cx="101" cy="76" r="10.6" fill="none" stroke="${mk}" stroke-width=".7"/>${l('M115 65c5-3 8 3 13 0s8 3 13 0s8 3 14 0M116 71.500c5-3 8 3 13 0s8 3 13 0s8 3 14 0M116 78c5-3 8 3 13 0s8 3 13 0s8 3 14 0M115 84.500c5-3 8 3 13 0s8 3 13 0s8 3 14 0',mk,1.1)}<text x="101" y="79" text-anchor="middle" font-family="Hanken" font-weight="700" font-size="8.5" fill="${mk}">${age}</text></g>`;
    return{o,a:g+p(o,u)+p(st,'#00000026','transform="translate(.6 1)"')+p(st,'#fbfaf5')+art+mark+l('M13 108.5H159','#1d2b3a40'),h:T(title,13,10,92,'font-size:17.5px;line-height:18.6px;font-weight:500;letter-spacing:-.015em')+F(site,[],'color:#1d2b3a;font-size:11.5px')};
  },
  // a colour, painted out
  paint({hex,age}){
    const r=rnd(hex),o=rr(0,0,172,134,3),[g,u]=grad('#f7f5ef','#ebe7dc');
    // three passes of a flat brush: every bristle is a round-ended line of its own length
    let d='',hi='',lo='';for(let k=0;k<3;k++){const y0=15+k*29.5,tilt=(r()-.5)*3,bow=(r()-.5)*4,far=142+r()*12;for(let i=0;i<9;i++){const y=y0+i*3.5,e=Math.abs(i-4),x1=15+e*e*.35+r()*3.5,x2=far-e*e*.5-r()*16+(r()<.25?9:0),q=(c)=>`M${N(x1+c)} ${N(y)}Q${N((x1+x2)/2)} ${N(y+bow)} ${N(x2-c)} ${N(y+tilt)}`;d+=q(0);if(i==2||i==6)hi+=q(9+r()*22);if(i==4||i==8)lo+=q(7+r()*30)}}
    return{o,a:g+p(o,u)+l(d,hex,5,'stroke-linecap="round"')+l(hi,'#fff',.8,'opacity=".17" stroke-linecap="round"')+l(lo,'#000',.9,'opacity=".14" stroke-linecap="round"'),h:T(hex,13,109,100,'font-size:15px;line-height:17px;font-weight:620;letter-spacing:.01em','sans')+`<div class="f" style="left:auto;right:13px;bottom:11px"><i>${age}</i></div>`};
  },
  // a document, clipped together
  clipped({name,kind,meta}){
    const top='M4 7H168V131a3 3 0 0 1-3 3H7a3 3 0 0 1-3-3z',o='M2 9L170 5L171 131a3 3 0 0 1-3 3H5a3 3 0 0 1-3-3z',[g,u]=grad('#f8f8f6','#e9e9e5');
    return{o,a:g+`<g class="mv s1">${p('M2 9L168 6V134H4z','#c6c6c0')}</g><g class="mv s2">${p('M4 7L170 5L171 134H4z','#d8d8d2')}</g>`+p(top,u)+l('M17 71.5H155M17 80.5H155M17 89.5H155M17 98.5H112','#1d1b181f',2.4)+l('M29 22V8a5.5 5.5 0 0 0-11 0V27a8 8 0 0 0 16 0V6','#0000002e',2.3,'transform="translate(.8 1.2)" stroke-linecap="round"')+l('M29 22V8a5.5 5.5 0 0 0-11 0V27a8 8 0 0 0 16 0V6','#c23a2b',2.3,'stroke-linecap="round"'),
      h:T(name,44,18,116,'font-size:21px;line-height:22px;font-weight:520;letter-spacing:-.02em')+F(kind,meta,'left:17px')};
  },
  // a spreadsheet, as a page of a ledger
  ledger({name,kind,meta}){
    let g='';for(let i=0;i<6;i++)g+=`M0 ${50.5+i*12}H172`;const o=rr(0,0,172,134,3),[gr,u]=grad('#e3ead9','#d3ddc8');
    return{o,a:gr+p(o,u)+p(box(0,50.5,30,60),'#1f534314')+l(g,'#2f6b5250')+l('M30.5 38V110.5M77.5 38V110.5M124.5 38V110.5','#2f6b5270')+l('M0 38.5H172','#1f5343',1.4)+l('M126 98.5H170M126 101H170','#b8402c',.9),
      h:T(name,13,11,150,'font-size:21px;line-height:23px;font-weight:520;letter-spacing:-.02em;color:#17392d')+['A','B','C','D'].map((c,i)=>T(c,[0,30,77,124][i],39,[30,47,47,48][i],'text-align:center;font-size:9.5px;line-height:11px;font-weight:600;color:#1f5343;opacity:.75','sans')).join('')+F(kind,meta,'color:#17392d')};
  },
  // an archive, as a parcel
  parcel({name,kind,meta}){
    const o=rr(0,0,172,134,5),[g,u]=grad('#c69a68','#b08350'),s='#efe3c8',d='#7d5730';
    return{o,a:g+p(o,u)+p('M0 5L16 38V96L0 129z','#00000014')+p('M172 5L160 38V96L172 129z','#0000001c')+l('M0 38.5H172M131.5 0V134','#0000002e',3,'transform="translate(.8 1.2)"')+l('M0 38.5H172M131.5 0V134',s,2.2)+l('M0 38.5H172M131.5 0V134',d,.5,'stroke-dasharray="1.6 1.6" opacity=".6"')+
      `<g class="mv bow">${l('M131 38C117 21 104 24 108 33c3 7 14 7 23 5C145 21 158 24 154 33c-3 7-14 7-23 5M131 38l-10 17M131 38l11 15',s,2.2,'stroke-linecap="round"')}<circle cx="131" cy="38" r="3.6" fill="${s}"/></g>`+p(rr(12,52,108,52,2),'#0000002b','transform="translate(.6 1.4)"')+p(rr(12,52,108,52,2),'#f5f0e4')+l(rr(15,55,102,46,1),'#b8402c',.8),
      h:T(name,21,61,94,'font-size:16.5px;line-height:17.5px;font-weight:520;letter-spacing:-.015em')+F(kind,meta,'color:#2f1d0c')};
  },
  // a recording, on tape
  cassette({name,kind,meta}){
    const o=rr(0,6,172,124,7)+hole(56,75,6.4)+hole(116,75,6.4),[g,u]=grad('#3a5f8c','#2b4a70');
    const reel=x=>`<g class="reel"><circle cx="${x}" cy="75" r="9.5" fill="none" stroke="#f3efe4" stroke-width="3"/>${l([0,60,120,180,240,300].map(a=>{const c=Math.cos(a*Math.PI/180),s=Math.sin(a*Math.PI/180);return`M${N(x+8*c)} ${N(75+8*s)}L${N(x+4.6*c)} ${N(75+4.6*s)}`}).join(''),'#f3efe4',2)}</g>`;
    return{o,a:g+p(o,u,'fill-rule="evenodd"')+p(rr(11,14,150,83,4)+rr(35,59,102,32,16),'#f3efe4','fill-rule="evenodd"')+p(box(11,46,150,5),'#d2623a')+p(box(11,53,150,2.4),'#d2623a')+p(rr(35,59,102,32,16)+hole(56,75,6.4)+hole(116,75,6.4),'#16202c','fill-rule="evenodd"')+p(`M76 62a24 24 0 0 1 0 26H92a26 26 0 0 1 0-26z`,'#5b4334')+reel(56)+reel(116)+l('M20 42.5H152','#1d1b1830',.8),
      h:T(name,20,21,136,'font-style:italic;font-size:18px;line-height:20px;font-weight:520')+F(kind,meta,'color:#eef1f4;bottom:15px;left:15px')};
  },
  // something secret, sealed
  sealed({kind,left}){
    const o=rr(0,0,172,134,5),[g,u]=grad('#7d2b38','#64202c');
    return{o,a:g+p(o,u)+p('M0 129L64 62H108L172 129a5 5 0 0 1-5 5H5a5 5 0 0 1-5-5z','#ffffff0b')+p('M2 1.5H170L94 65a12 12 0 0 1-16 0z','#0000002e','transform="translate(0 2)"')+p('M2 1H170L94 64a12 12 0 0 1-16 0z','#8c3341')+wax(86,62,'M81 62a3.6 3.6 0 1 1 0 .1M84.6 62H94M91 62v3.4M94 62v3'),
      h:T(kind,13,92,140,'color:#fbece0;font-size:17px;line-height:18px;font-weight:520;letter-spacing:-.01em')+F('',[left],'color:#fbece0;gap:0')};
  },
  // a payment card, in the same red paper
  sleeve({kind,left}){
    const o='M14 0H158a5 5 0 0 1 5 5V44H167a5 5 0 0 1 5 5V129a5 5 0 0 1-5 5H5a5 5 0 0 1-5-5V49a5 5 0 0 1 5-5H9V5a5 5 0 0 1 5-5z',[g,u]=grad('#7d2b38','#64202c'),[g2,u2]=grad('#6d7c8d','#4b5968',1,1);
    const pocket='M5 44H66a20 20 0 0 0 40 0H167a5 5 0 0 1 5 5V129a5 5 0 0 1-5 5H5a5 5 0 0 1-5-5V49a5 5 0 0 1 5-5z';
    return{o,a:g+g2+`<g class="mv peek">${p(rr(9,0,154,90,6),u2)+p(box(9,12,154,18),'#15181c')}</g>`+p(pocket,'#00000040','transform="translate(0 -1.6)"')+p(pocket,u)+l('M5 44.6H66a20 20 0 0 0 40 0H167','#ffffff2e',1),
      h:T(kind,13,92,140,'color:#fbece0;font-size:17px;line-height:18px;font-weight:520;letter-spacing:-.01em')+F('',[left],'color:#fbece0;gap:0')};
  },
  print({src,kind,age}){
    const o=rr(0,0,172,134,2),id='c'+uid++;
    return{o,a:p(o,'#f6f4ee')+`<clipPath id="${id}"><path d="${box(6,6,160,122)}"/></clipPath><image href="${src}" x="6" y="6" width="160" height="122" preserveAspectRatio="xMidYMid slice" clip-path="url(#${id})"/>`,h:F(kind,[age],'color:#fff;left:14px;bottom:13px;text-shadow:0 0 4px #000a')};
  }
};
// a wax seal: a slightly uneven disc with a stamped picture
function wax(x,y,mark){
  let d='';const r=rnd('wax');for(let i=0;i<=14;i++){const a=i/14*Math.PI*2,q=i==14?0:(r()-.5)*2.2;d+=(i?'L':'M')+N(x+(18.5+q)*Math.cos(a))+' '+N(y+(18.5+q)*Math.sin(a))}
  return`<g class="mv seal">${p(d+'z','#0000004d',`transform="translate(.5 2)" stroke="#0000004d" stroke-width="3" stroke-linejoin="round"`)+p(d+'z','#d39b3a','stroke="#d39b3a" stroke-width="4" stroke-linejoin="round"')}<circle cx="${x}" cy="${y}" r="13.4" fill="#bd852b"/>${l(`M${x-13.4} ${y}a13.4 13.4 0 0 1 26.8 0`,'#8f6119',1.2)+l(mark,'#fbe6b6',2,'stroke-linecap="round" stroke-linejoin="round"')}</g>`;
}

const cards=[
  ['sheet',{text:'Gate code is on the fridge.',kind:'Text',age:'now'}],
  ['postcard',{title:'How glaciers carve a valley',site:'nps.gov',age:'4m'}],
  ['ticket',{text:'48 291 077',kind:'Number',age:'6m'}],
  ['paint',{hex:'#E2B890',age:'9m'}],
  ['cassette',{name:'Voice memo 12',kind:'M4A',meta:['3:41','12m']}],
  ['sealed',{kind:'API key',left:'Deletes in 26 min'}],
  ['leaf',{text:'Meeting moved to Thursday, 3 pm, same room.',when:'Thursday, 3 pm',kind:'Text',age:'18m'}],
  ['print',{src:'../shared/img/carina.webp',kind:'Image',age:'21m'}],
  ['punched',{text:'git push origin main',kind:'Command',age:'24m'}],
  ['pad',{items:['Eggs','Lemons','Sourdough','The good butter','Something green'],kind:'List',age:'31m',star:1}],
  ['parcel',{name:'Photos from Lisbon',kind:'ZIP',meta:['1.2 GB','40m']}],
  ['airmail',{text:'Kanalstraat 14, 3531 CJ Utrecht',kind:'Address',age:'52m'}],
  ['paint',{hex:'#2F6FD6',age:'1h'}],
  ['clipped',{name:'Boarding pass',kind:'PDF',meta:['212 KB','1h']}],
  ['printout',{code:'.hallway {\n  color: #E2B890;\n  margin: 0 auto;\n  rotate: 2deg;\n}',kind:'CSS',age:'1h'}],
  ['clipping',{text:'The light in the hallway only works if you leave the kitchen door open, which nobody has ever been able to explain, and by now we would miss it.',kind:'Text',age:'2h'}],
  ['sleeve',{kind:'Credit card',left:'Deletes in 9 min'}],
  ['ledger',{name:'Budget 2026',kind:'XLSX',meta:['48 KB','2h']}],
  ['postcard',{title:'Sourdough, the slow way',site:'kingarthurbaking.com',age:'3h',star:1}],
  ['paint',{hex:'#1C3B34',age:'3h'}]
];
const star='<svg class="star" viewBox="0 0 20 20"><path d="M10 1.6l2.5 5.3 5.8.7-4.3 4 1.1 5.8L10 14.6l-5.1 2.8L6 11.6l-4.3-4 5.8-.7z" fill="#d99a24" stroke="#fff6df" stroke-width="1.6" stroke-linejoin="round" paint-order="stroke"/></svg>';
const act='<div class="act" aria-hidden="true"><span><svg viewBox="0 0 12 12"><path d="M2 3.2h8M4.6 3V1.8h2.8V3M3 3.4l.5 6.8h5L9 3.4"/></svg></span><span><svg viewBox="0 0 12 12"><path d="M1 6s1.8-3.4 5-3.4S11 6 11 6 9.200 9.400 6 9.400 1 6 1 6z"/><circle cx="6" cy="6" r="1.300"/></svg></span><span><svg viewBox="0 0 12 12"><path d="M6 1.300l1.450 3 3.300.45-2.400 2.300.6 3.250L6 8.750l-2.950 1.550.6-3.250-2.400-2.300 3.300-.45z"/></svg></span></div>';
function make([type,data]){
  const{o,a,h}=things[type](data),b=document.createElement('button');b.type='button';b.className='c '+type;
  const outer=o.split(/(?=M)/)[0];
  b.innerHTML=`<svg viewBox="0 0 172 134" aria-hidden="true"><path class="ring a" d="${outer}"/><path class="ring b" d="${outer}"/><path class="sh" d="${o}" fill-rule="evenodd" transform="translate(0 1.6)"/>${a}<path class="dim" d="${o}" fill-rule="evenodd"/></svg>${h}${data.star?star:''}${act}`;
  b.onclick=()=>{const was=b.classList.contains('on');b.parentNode.querySelectorAll('.on').forEach(n=>n.classList.remove('on'));if(!was)b.classList.add('on')};
  return b;
}
const row=document.getElementById('row'),stage=document.getElementById('stage');
cards.forEach(c=>row.append(make(c)));
// index, x, y, size, turn
const lay=[[0,70,90,2.1,-3],[1,470,70,1.75,2],[8,820,96,1.95,-1.5],[4,1185,70,1.35,4],
[3,96,440,1.45,2.5],[9,390,420,1.85,-2],[5,745,430,1.6,3],[15,1060,400,1.95,1.5],
[10,60,700,1.9,1.5],[12,430,735,1.3,-4],[7,700,700,2.15,-1],[2,1110,735,1.6,-3],
[13,110,1020,1.6,-2.5],[11,425,1000,1.8,2],[16,780,1050,1.5,2.5],[14,1080,1010,1.85,-1.5],
[18,60,1330,1.85,2],[6,420,1300,1.9,-1.5],[19,790,1340,1.3,3.5],[17,1050,1320,1.9,1]];
function place(){
  const w=document.documentElement.clientWidth,phone=w<700,z=phone?w/390:w/1440;stage.style.zoom=z;
  stage.style.width=phone?'390px':'';stage.style.height=phone?'1680px':'';
  [...stage.children].forEach((b,i)=>{const[,x,y,s,r]=lay[i];b.style.zoom=phone?1.03:s;b.style.left=(phone?(i%2?198:9)/1.03:x/s)+'px';b.style.top=(phone?(24+(i>>1)*163+(i%2?16:0))/1.03:y/s)+'px';b.style.setProperty('--r',(phone?r*.6:r)+'deg')});
}
lay.forEach(([i])=>stage.append(make(cards[i])));place();addEventListener('resize',place);
row.addEventListener('wheel',e=>{if(!e.shiftKey&&Math.abs(e.deltaY)>Math.abs(e.deltaX)){const m=row.scrollWidth-row.clientWidth,n=row.scrollLeft+e.deltaY;if(n>0&&n<m||row.scrollLeft>0&&row.scrollLeft<m){row.scrollLeft=n;e.preventDefault()}}},{passive:false});
const th=document.querySelector('.theme');th.onclick=()=>{const d=document.documentElement,L=d.classList.toggle('light');d.classList.toggle('dark',!L);th.textContent=L?'Dark':'Light';th.setAttribute('aria-pressed',L)};
