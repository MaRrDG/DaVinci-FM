/* DaVinci FM, landing page: the radio player, the mini-player bar, the live data (song, who is
   listening, the dedications), the copy-a-command action and the cars passing in the background.
   No dependencies. Text from the server (song, names, dedications) is only ever set with
   textContent, never as markup. The easter eggs are in eggs.js. */
(function(){
"use strict";
var d=document,root=d.documentElement;
function $(id){return d.getElementById(id)}
function all(sel){return Array.prototype.slice.call(d.querySelectorAll(sel))}
function el(t,c,x){var e=d.createElement(t);if(c)e.className=c;if(x!=null)e.textContent=x;return e}

/* ---------- player ----------
   One <audio>, two sets of controls (the station and the mini-player) kept in sync through
   data-player on <html>: idle | loading | playing | error. Pausing a live stream drops the
   connection, so play again lands on "now", not where it stopped. The stream is the chosen
   station's, /live/<id>; the choice ("Ce cumetrie vrei?") is remembered in this browser, and
   picking another one while playing switches the stream at once. */
var audio=$("audio"),STREAM=audio&&audio.getAttribute("src");
var plays=all(".js-play"),vols=all(".js-vol"),mutes=all(".js-mute");
var statusEl=d.querySelector(".js-status"),barStatus=d.querySelector(".js-bar-status");
var state="idle",giveUp=0,played=false,heroOut=false;
var MSG={loading:"Intrăm în local…",error:"Lăutarii își acordă viorile. Mai încearcă."};
var picker=$("cumetrii"),cums=all(".js-cum"),songs={},nowT=0;
function nameOf(id){var n="";cums.forEach(function(b){if(b.getAttribute("data-id")===id)n=b.textContent});return n}
var station=picker?picker.getAttribute("data-default"):"";
try{var keep=localStorage.getItem("dfm-station");if(keep&&nameOf(keep))station=keep}catch(e){}
/* the song when the station sends one, else the station's own name */
function showSong(){var t=songs[station]||nameOf(station)||"Manele non-stop · LIVE";all(".js-song").forEach(function(e){e.textContent=t})}
function showStation(){
cums.forEach(function(b){b.setAttribute("aria-pressed",b.getAttribute("data-id")===station?"true":"false")});
var n=nameOf(station);if(n)all(".js-station").forEach(function(e){e.textContent=n});showSong()}
function set(s){
state=s;root.setAttribute("data-player",s);clearTimeout(giveUp);
var on=s==="playing"||s==="loading";
plays.forEach(function(b){b.setAttribute("aria-pressed",on?"true":"false");b.setAttribute("aria-label",on?"Oprește radioul":"Ascultă radioul")});
statusEl.textContent=barStatus.textContent=MSG[s]||"";
if(s==="loading")giveUp=setTimeout(fail,12000)}
function drop(){audio.pause();if(audio.getAttribute("src")){audio.removeAttribute("src");audio.load()}}
function fail(){drop();set("error")}
function start(){
played=true;syncBar();set("loading");audio.src=station?STREAM+"/"+encodeURIComponent(station):STREAM;
var p=audio.play();if(p&&p.catch)p.catch(function(e){if(e&&e.name==="AbortError")return;if(state==="loading")fail()});
/* the station's song is known a few seconds after its stream opens: ask once, then the usual poll */
clearTimeout(nowT);nowT=setTimeout(function(){get("/api/now",song)},6000)}
function stop(){drop();set("idle")}
if(audio&&STREAM){
/* preload="none" plus no src until play: nothing is downloaded before the click */
audio.removeAttribute("src");
audio.addEventListener("playing",function(){if(audio.getAttribute("src"))set("playing")});
audio.addEventListener("waiting",function(){if(state==="playing")set("loading")});
audio.addEventListener("error",function(){if(audio.getAttribute("src")&&(state==="loading"||state==="playing"))fail()});
plays.forEach(function(b){b.addEventListener("click",function(){state==="playing"||state==="loading"?stop():start()})});
cums.forEach(function(b){b.addEventListener("click",function(){
var id=b.getAttribute("data-id");if(id===station)return;station=id;
try{localStorage.setItem("dfm-station",id)}catch(e){}
showStation();if(state==="playing"||state==="loading")start()})});
}else root.classList.add("no-radio");
set("idle");showStation();

/* volume, remembered between visits */
var saved=NaN,muted=false;
try{saved=parseInt(localStorage.getItem("dfm-vol"),10)}catch(e){}
function vol(v){
v=Math.max(0,Math.min(100,v));if(audio)audio.volume=v/100;
vols.forEach(function(r){r.value=v;r.style.setProperty("--fill",v+"%")});
try{localStorage.setItem("dfm-vol",String(v))}catch(e){}}
vol(isNaN(saved)?80:saved);
function mute(m){muted=m;if(audio)audio.muted=m;mutes.forEach(function(b){b.setAttribute("aria-pressed",m?"true":"false");b.setAttribute("aria-label",m?"Pornește sonorul":"Fără sonor")})}
vols.forEach(function(r){r.addEventListener("input",function(){vol(+r.value);if(muted)mute(false)})});
mutes.forEach(function(b){b.addEventListener("click",function(){mute(!muted)})});

/* mini-player: only once play was pressed (loading, playing, or paused after), and only while
   the big controls are scrolled out of view */
var bar=$("bar"),top=$("top"),controls=$("controls");
function syncBar(){var show=played&&heroOut;
bar.classList.toggle("on",show);d.body.classList.toggle("bar-on",show);
if(show)bar.removeAttribute("inert");else bar.setAttribute("inert","")}
if("IntersectionObserver" in window&&controls)new IntersectionObserver(function(es){es.forEach(function(e){
heroOut=!e.isIntersecting&&e.boundingClientRect.top<0;syncBar()})},{rootMargin:"-68px 0px 0px 0px"}).observe(controls);
addEventListener("scroll",function(){top.classList.toggle("scrolled",scrollY>8)},{passive:true});

/* ---------- live data: one poll for everything, every 20 s ---------- */
/* Romanian counting, the same rule as ro_count in src/i18n.rs: 1 server, 2 servere, 20 de servere */
function nr(n,one,many){var r=n%100;return n===1?"1 "+one:(n===0||(r>=1&&r<20))?n+" "+many:n+" de "+many}
function get(u,f){fetch(u,{cache:"no-store"}).then(function(r){return r.ok?r.json():null}).then(function(j){if(j)f(j)}).catch(function(){})}
function song(j){songs=j.stations&&typeof j.stations==="object"?j.stations:{};showSong()}
function crowd(j){
var t="",web=typeof j.web_listeners==="number"?j.web_listeners:0;
if(typeof j.playing==="number"&&typeof j.listeners==="number")
t=j.playing>0?"Acum în local: "+nr(j.playing,"server","servere")+", "+nr(j.listeners,"ascultător","ascultători")+".":"Acum în local: liber la mese. Primul venit alege masa.";
if(web>0)t+=(t?" ":"")+"Pe site: "+nr(web,"ascultător","ascultători")+".";
if(t)all(".js-crowd").forEach(function(e){e.textContent=t})}

/* "Dedicații de la mese": /api/dedications, newest first. The first one is "La microfon" only
   when the server marks it live; it stays on air 2 minutes after `at`, counted down by the bar.
   The rest go in "Mai devreme". The quote's size steps down with its length. */
var mic=$("mic"),caiet=$("caiet"),caietGol=$("caiet-gol");
var SLOT=120,end=0,tickT=0,shown="";
function m(c){return mic.querySelector(".js-mic-"+c)}
function ago(at){var s=Math.max(0,Math.floor(Date.now()/1000)-at),mi=Math.floor(s/60),h=Math.floor(mi/60),dd=Math.floor(h/24);
if(mi<1)return "chiar acum";if(mi<60)return mi===1?"acum un minut":"acum "+nr(mi,"min","min");
if(h<24)return h===1?"acum o oră":"acum "+nr(h,"oră","ore");return dd===1?"acum o zi":"acum "+nr(dd,"zi","zile")}
function size(t){var n=t.length;return n<=10?"q-xs":n<=32?"q-s":n<=70?"q-m":n<=130?"q-l":"q-xl"}
function off(any){
clearInterval(tickT);end=0;shown="";m("on").hidden=true;m("off").hidden=false;mic.classList.add("is-off");m("masa").textContent="Liber";
m("off-big").textContent=any?"Acum nu se citește nicio dedicație.":"Nicio dedicație încă.";
m("off-sub").textContent=any?"Microfonul e liber. Alături, în carnetul ospătarului, ce s-a cerut la mese.":"Lăutarul își acordă vioara. Prima e a ta."}
function count(){
var s=Math.round(end-Date.now()/1000);if(s<=0){off(true);return}
m("fill").style.transform="scaleX("+(s/SLOT).toFixed(4)+")";
m("left").textContent="încă "+Math.floor(s/60)+":"+String(s%60).padStart(2,"0")+" la microfon"}
function onAir(e){
var key=e.at+"|"+e.table+"|"+e.from+"|"+e.to;if(key===shown&&end)return;shown=key;
var from=m("from"),to=m("to"),line=m("line"),fill=m("fill");
from.textContent=from.title=e.from;to.textContent=to.title=e.to;
line.textContent=e.line;line.parentNode.className=size(e.line);m("masa").textContent="Masa "+e.table;
m("on").hidden=false;m("off").hidden=true;mic.classList.remove("is-off");
end=e.at+SLOT;clearInterval(tickT);
fill.style.transition="none";count();void fill.offsetWidth;fill.style.transition="";
tickT=setInterval(count,1000)}
function row(e){
var li=el("li"),tile=el("span","tile",String(e.table));tile.setAttribute("aria-label","Masa "+e.table);li.appendChild(tile);
var who=el("span","who"),a=el("span","nm",e.from),b=el("span","nm",e.to),arr=el("span","to","→");
a.title=e.from;b.title=e.to;arr.setAttribute("aria-label","pentru");
who.appendChild(a);who.appendChild(d.createTextNode(" "));who.appendChild(arr);who.appendChild(d.createTextNode(" "));who.appendChild(b);
li.appendChild(who);li.appendChild(el("span","when",ago(e.at)));
var w=el("p","what",e.line);w.title=e.line;li.appendChild(w);return li}
function dedications(list){
if(!Array.isArray(list))return;
var first=list[0],live=!!first&&first.live===true;
if(live)onAir(first);else off(list.length>0);
var rest=list.slice(live?1:0,live?6:5);
caiet.replaceChildren.apply(caiet,rest.map(row));caiet.hidden=!rest.length;caietGol.hidden=!!rest.length}
if(mic&&caiet)caiet.hidden=true;

function poll(){
get("/api/now",song);
get("/api/stats",crowd);
if(mic&&caiet)get("/api/dedications",dedications)}
poll();setInterval(poll,20000);

/* ---------- the menu: click a command, it goes to the clipboard ---------- */
var note=$("copied"),noteT=0;
function say(t){note.textContent=t;note.classList.add("on");clearTimeout(noteT);noteT=setTimeout(function(){note.classList.remove("on")},2200)}
all(".copy").forEach(function(b){b.addEventListener("click",function(){
var c=b.getAttribute("data-cmd"),ok=function(){say("Am copiat "+c+". Lipește-l pe Discord.")},no=function(){say("Scrie "+c+" pe Discord.")};
if(navigator.clipboard&&navigator.clipboard.writeText)navigator.clipboard.writeText(c).then(ok,no);else no()})});
})();

/* ---------- cars in the background ----------
   An E60, an E39 or a Golf 4 drives past (the first one 2-6 s after load, then every 9-25 s,
   rarely a skip), never the same car twice in a row. The photos face left: right-to-left shows
   them as they are, left-to-right mirrors them (.ltr). Click a car: lei fly and the godson tips
   the godfather ("dfm:tip"). About one pass in 40 the car is gold. About one pass in 6, never two
   in a row, is a burnout: the car rolls in, stops, spins its rear wheel in a cloud of tyre smoke
   with the back squatting, then launches. ?car=now forces a pass at once, ?car=burnout a burnout
   pass, for checking. window.dfmCar("e60"|"e39"|"golf") sends that car now (the easter eggs use
   it); false when the layer is off (small screen, reduced motion). */
(function(){
var car=document.querySelector(".car"),road=document.querySelector(".car-road");if(!car||!car.animate)return;
if(matchMedia("(prefers-reduced-motion: reduce)").matches)return;
var img=car.querySelector("img"),eye=car.querySelector(".car-eye");
/* size: share of the E60's width; eye: headlight position in the photo, in %; wheel: where the
   rear tyre touches the road, in % (the photos face left, so it is on the right) */
var CARS=[{name:"e60",src:"/e60.png",size:1,eye:[11.6,42.5],wheel:[72.8,72]},
{name:"e39",src:"/e39.png",size:.97,eye:[11,47],wheel:[74,71]},
{name:"golf",src:"/golf4.png?v=2",size:.72,eye:[4.5,52],wheel:[81,96]}];
var busy=false,last=-1,run=null,gold=false,lastTip=0,leuReady=false,smoke=null;
/* the chance of a burnout grows with the passes since the last one: never the next one or the
   one after, then 10%, 15%, 25%, 40%, 60%, then sure (one in about 6 on average) */
var since=0,HAZARD=[0,0,0,.1,.15,.25,.4,.6,1];
function burnNext(){since++;if(Math.random()<HAZARD[Math.min(since,HAZARD.length-1)]){since=0;return true}return false}
function pick(name){var i;
if(name){for(i=0;i<CARS.length;i++)if(CARS[i].name===name){last=i;return CARS[i]}}
do{i=Math.floor(Math.random()*CARS.length)}while(i===last&&CARS.length>1);last=i;return CARS[i]}
/* tyre smoke: soft grey puffs (CSS radial gradients, blurred) born at the rear wheel, behind the
   car (under it in the page, so the car stays clickable and in front), drifting
   back and up, growing and fading; at most 40 alive, each removed when its animation ends */
var MAX_PUFFS=40,alive=0;
function puff(c,ltr,strong){
if(alive>=MAX_PUFFS)return;
var r=car.getBoundingClientRect();if(!r.width)return;
var x=r.left+r.width*(ltr?100-c.wheel[0]:c.wheel[0])/100,y=r.top+r.height*c.wheel[1]/100;
var s=r.width*(.1+Math.random()*.08),back=ltr?-1:1;
var p=document.createElement("div");p.className="puff";
p.style.left=x+"px";p.style.top=y+"px";p.style.width=p.style.height=s+"px";
road.insertBefore(p,car);alive++;
var dx=back*s*(1.8+Math.random()*3),dy=-s*(.4+Math.random()*1.2),g=2+Math.random()*1.8,x0=back*s*.25;
var a=p.animate([{transform:"translate(calc(-50% + "+x0+"px),-60%) scale(.35)",opacity:strong?.75:.45},
{transform:"translate(calc(-50% + "+dx*.35+"px),calc(-60% + "+dy*.3+"px)) scale("+g*.5+")",opacity:strong?.6:.35,offset:.25},
{transform:"translate(calc(-50% + "+dx+"px),calc(-60% + "+dy+"px)) scale("+g+")",opacity:0}],
{duration:1300+Math.random()*900,easing:"cubic-bezier(.2,.6,.4,1)"});
a.onfinish=a.oncancel=function(){p.remove();alive--}}
/* puffs from `from` to `to` (ms after the pass starts), thick while the car stands */
function burn(c,ltr,ms){
var t0=performance.now(),next=0,on=true,shake;
var from=ms*.22,stand=ms*.3,launch=ms*.64,to=ms*.82;
/* the back squats and the body shakes while the wheel spins */
img.style.transformOrigin="22% 92%";
shake=img.animate([{transform:"translate(0,0) rotate(0)"},{transform:"translate(-1px,1px) rotate(.7deg)"},
{transform:"translate(1px,0) rotate(.35deg)"},{transform:"translate(0,1px) rotate(.8deg)"},{transform:"translate(0,0) rotate(.4deg)"}],
{duration:140,delay:stand,iterations:Math.max(1,Math.round((launch-stand)/140))});
function frame(now){
if(!on)return;var t=now-t0;
if(t>to){stop();return}
if(t>=from&&t>=next){var standing=t>=stand&&t<launch;puff(c,ltr,standing);next=t+(standing?45:110)}
requestAnimationFrame(frame)}
function stop(){if(!on)return;on=false;shake.cancel();img.style.transformOrigin="";if(smoke===stop)smoke=null}
requestAnimationFrame(frame);return stop}
function pass(name,forceBurn){
if(busy||document.hidden||getComputedStyle(road).display==="none")return;busy=true;
if(!leuReady){leuReady=true;(new Image()).src="/leu.jpg"}
var c=pick(name);eye.style.left=c.eye[0]+"%";eye.style.top=c.eye[1]+"%";
car.style.setProperty("--size",c.size);
gold=Math.random()<1/40;car.classList.toggle("gold",gold);
var burnout=forceBurn?(since=0,true):burnNext();
function go(){
var ltr=Math.random()<.5,w=car.offsetWidth||400,vw=innerWidth,ms=4000+Math.random()*3000;
car.classList.toggle("ltr",ltr);
var from=ltr?-w:vw,to=ltr?vw:-w,frames;
car.style.visibility="visible";
if(burnout){
/* stop with room behind the car for the smoke, then launch */
var at=ltr?vw*(.72-Math.random()*.14)-w:vw*(.28+Math.random()*.14);at=Math.max(0,Math.min(vw-w,at));
var fwd=ltr?1:-1;ms=5600+Math.random()*1200;
frames=[{transform:"translateX("+from+"px)",easing:"cubic-bezier(.25,.7,.45,1)"},
{transform:"translateX("+at+"px)",offset:.3},
{transform:"translateX("+(at+fwd*8)+"px)",offset:.64,easing:"cubic-bezier(.6,0,.9,.55)"},
{transform:"translateX("+to+"px)"}];
}else frames=[{transform:"translateX("+from+"px)"},{transform:"translateX("+to+"px)"}];
var a=run=car.animate(frames,{duration:ms,easing:"linear"});
if(burnout)smoke=burn(c,ltr,ms);
a.onfinish=a.oncancel=function(){if(run!==a)return;if(smoke)smoke();car.style.visibility="hidden";busy=false;run=null}}
if(img.getAttribute("src")===c.src&&img.complete&&img.naturalWidth)go();
else{img.onload=function(){img.onload=null;go()};img.onerror=function(){busy=false};img.src=c.src}}
function later(){setTimeout(function(){if(Math.random()<.9)pass();later()},9000+Math.random()*16000)}
if(/[?&]car=burnout\b/.test(location.search))setTimeout(function(){pass(null,true)},300);
else if(/[?&]car=now\b/.test(location.search))setTimeout(pass,300);
else setTimeout(pass,2000+Math.random()*4000);
later();
window.dfmCar=function(name){
if(getComputedStyle(road).display==="none")return false;
if(run){var r=run;run=null;r.cancel();if(smoke)smoke();car.style.visibility="hidden"}busy=false;pass(name);return true};

/* a click on the car: a fistful of lei and the line every wedding knows */
function tip(x,y){
var now=Date.now();if(now-lastTip<700)return;lastTip=now;
var big=gold,n=big?130:26;
for(var i=0;i<n;i++){
var b=document.createElement("img");b.src="/leu.jpg";b.alt="";b.className="leu";
b.style.left=x+"px";b.style.top=y+"px";document.body.appendChild(b);
var ang=-Math.PI/2+(Math.random()-.5)*2.2,sp=180+Math.random()*(big?520:320),dx=Math.cos(ang)*sp,dy=Math.sin(ang)*sp,
fall=innerHeight-y+120,rot=(Math.random()-.5)*1080,t=1600+Math.random()*(big?2000:1200);
var a=b.animate([{transform:"translate(-50%,-50%) rotate(0)",opacity:1},
{transform:"translate(calc(-50% + "+dx+"px),calc(-50% + "+dy+"px)) rotate("+rot/2+"deg)",opacity:1,offset:.35},
{transform:"translate(calc(-50% + "+dx*1.4+"px),calc(-50% + "+fall+"px)) rotate("+rot+"deg)",opacity:.9}],
{duration:t,easing:"cubic-bezier(.2,.6,.4,1)"});
a.onfinish=(function(e){return function(){e.remove()}})(b)}
var s=document.createElement("div");s.className="nasu";s.textContent=big?"Nașu' a dat tot!":"Finu' pentru nașu'!";
s.style.left=Math.min(Math.max(x,160),innerWidth-160)+"px";s.style.top=Math.max(y-40,90)+"px";
document.body.appendChild(s);setTimeout(function(){s.remove()},2200);
document.dispatchEvent(new CustomEvent("dfm:tip",{detail:{gold:big}}))}
car.addEventListener("click",function(e){tip(e.clientX,e.clientY)});
})();
