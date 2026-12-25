/* Type. One line of facts, the words under it, one big shape of letters under those.
   The ground says the kind: white words, dark code, blue link, yellow file, pink sound, red secret, half-dipped colour, picture. */
(()=>{
const esc=s=>String(s).replace(/&/g,'&amp;').replace(/</g,'&lt;');
const head=(what,d)=>`<span class="hd"><span>${esc(what)}</span><b>${d.star?'<i>*</i>':''}${d.age}</b></span>`;
const words=(s,big,n)=>`<span class="w ${big?'big':'small'}" style="--n:${n}">${s}</span>`;
/* two sizes only: large if the words stand in four lines of it, small otherwise */
const W={};'16\'|20.,:;|21ij!|22 |23I|24l|25()|29-|31f|33t|38/|39r|43sz|47L?|48cg|50evy|51ax|52FJP0123456789|53bdhknopqu|54EST|57BRZ|59Y|62U|63DK|64AVX|65N|66H&|67C|70G|71O|72w|75Q|81m|82M|83@|95W'.split('|').forEach(g=>[...g.slice(2)].forEach(c=>W[c]=g.slice(0,2)/100));
const wide=w=>[...w].reduce((n,c)=>n+(W[c==="\u00a0"?" ":c]||.6),0)*23;      // the face's own widths at the large size
const loud=s=>{let n=1,x=0;for(const w of s.split(' ')){const k=wide(w);if(k>149.6)return false;if(x&&x+5+k>149.6){n++;x=k}else x+=k+(x?5:0)}return n<=4&&n};
const hold=s=>s.replace(/(\d) (?=(?:[ap]m|km|kg|min|jan|feb|mar|apr|may|jun|jul|aug|sep|oct|nov|dec)\w*\b)/gi,'$1\u00a0');   // "3 pm" is never broken
const site=s=>{const p=s.replace(/^www\./,'').split('.');return p.length>2&&p[p.length-2].length<=3?p[p.length-3]:p[p.length-2]||p[0]};
const shape=(s,c='')=>`<span class="shape ${c}">${s}</span>`;
const ext=e=>{e=esc(e.toUpperCase());
  if(e=='ZIP'||e=='RAR'||e=='7Z'||e=='GZ')return shape([0,1,2,3].map(i=>`<i>${e}</i>`).join(''),'press');
  if(e=='XLSX'||e=='CSV'||e=='XLS'||e=='ODS')return shape([...e].map(l=>`<i>${l}</i>`).join(''),'cells');
  return shape(e)};
const FILE=d=>['file',d.size,words(esc(d.name),false,2)+ext(d.ext)];
const text=d=>{const s=hold(d.text);let t=esc(s);if(d.when)t=t.replace(esc(hold(d.when)),m=>`<em>${m}</em>`);const L=loud(s);return['text','Text',words(t,L,L?4:6)]};
const HOW={
  text,
  number:d=>['text','Number',words(esc(d.text),true,3)],
  address:d=>{const a=d.text.split(/,\s*/),L=a.map(loud),big=L.every(Boolean)&&L.reduce((x,y)=>x+y,0)<=4;return['text','Address',words(a.map(esc).join('<br>'),big,big?4:6)]},
  list:d=>{const n=d.items.length,a=n>6?d.items.slice(0,5).concat(`and ${n-5} more`):d.items;return['text','List',`<span class="w small list">${a.map(x=>`<span>${esc(x)}</span>`).join('')}</span>`]},
  code:d=>['code',d.lang,`<span class="w small mono">${esc(d.code)}</span>`],
  command:d=>['code',d.lang,`<span class="w big mono" style="--n:4">${esc(d.code)}<u></u></span>`],
  link:d=>['link',d.site.replace(/^www\./,''),words(esc(d.title),false,2)+shape(esc(site(d.site)))],
  colour:d=>['colour','Colour',words(d.hex.toUpperCase(),true,1)+`<span class="dip" style="background:${d.hex}"></span>`],
  audio:d=>['audio',d.size,words(esc(d.name),false,2)+shape([4,3,2,1,0].map(i=>`<i class="e${i}">${esc(d.ext)}</i>`).join(''),'echo')],
  secret:d=>['secret',`Deletes in ${d.left}`,words(esc(d.name),true,1)+'<span class="bars">'+[[12,52,66],[69,38,66],[112,48,66],[12,30,87],[47,64,87],[116,26,87],[12,76,108],[93,44,108]].map(([x,w,y])=>`<i style="left:${x}px;width:${w}px;top:${y}px"></i>`).join('')+'</span>'],
  image:d=>['image',`Image`,`<img src="${IMG+d.src}" alt="">`]};
design('type','Type',d=>{const [k,what,body]=(HOW[d.kind]||FILE)(d);return `<span class="t ${k}">${body}${head(what,d)}</span>`});
})();
