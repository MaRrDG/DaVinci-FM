/* DaVinci FM: the house's easter eggs. No dependencies, text only (never markup), nothing that
   traps focus or holds the golden button for long. Progress stays in localStorage when the
   browser allows it. Every egg below calls found(n) once; TOTAL is how many there are.
    1 typing "manele": wedding mode         9 double click "Meniu VIP": the secret menu
    2 typing bmw/e60/e39/golf: that car     10 click "Live": not a tape
    3 seven clicks on the album art         11 the night line, 00:00-05:00
    4 the golden car, clicked               12 copying from the page
    5 ten car clicks: the police            13 the 404 page
    6 leaving the tab and coming back       14 nasul() in the console
    7 a minute idle: the waiter             15 every tagline, one by one
    8 the bill: a receipt prints
   The landing page's markup they hook into: #logo (album art), #tagline, #night, #live,
   #bill and #bill-line, #menu-h, .station h1, .ticker-track ul; the cars come from site.js
   (window.dfmCar, the "dfm:tip" event).                                               */
(function(){
"use strict";
var TOTAL=15,KEY="dfm-oua",d=document,body=d.body;
var reduce=window.matchMedia&&matchMedia("(prefers-reduced-motion: reduce)").matches;
function load(k,s){try{return (s?sessionStorage:localStorage).getItem(k)}catch(e){return null}}
function save(k,v,s){try{(s?sessionStorage:localStorage).setItem(k,v)}catch(e){}}
function el(t,c,x){var e=d.createElement(t);if(c)e.className=c;if(x!=null)e.textContent=x;return e}
function $(id){return d.getElementById(id)}
var have=[];
try{have=JSON.parse(load(KEY)||"[]");if(!Array.isArray(have))have=[]}catch(e){have=[]}
have=have.filter(function(n,i){return n>=1&&n<=TOTAL&&have.indexOf(n)===i});
var baseTitle=d.title;

/* Toasts: polite, under the content, gone on their own */
var box=null;
function toast(text,kind,ms){
if(!box){box=el("div","toasts");box.setAttribute("role","status");box.setAttribute("aria-live","polite");body.appendChild(box)}
var t=el("p","toast"+(kind?" "+kind:""),text);box.appendChild(t);
while(box.children.length>3)box.removeChild(box.firstChild);
setTimeout(function(){t.classList.add("out");setTimeout(function(){t.remove()},450)},ms||3800)}
function found(n){
if(have.indexOf(n)>=0)return;have.push(n);save(KEY,JSON.stringify(have));
toast("Easter egg găsit: "+have.length+" din "+TOTAL,"egg");
if(have.length===TOTAL)setTimeout(function(){crown();toast("Le-ai găsit pe toate. De azi ești Nașul localului.","egg",6000)},900)}
function crown(){
baseTitle="Nașul localului | "+baseTitle.replace(/^Nașul localului \| /,"");d.title=baseTitle;
if(!d.querySelector(".nasul-badge"))body.appendChild(el("p","nasul-badge","Nașul localului"))}
if(have.length===TOTAL)crown();

/* 14. For whoever opens the kitchen door */
try{
console.log("%cDaVinci FM","font:800 30px 'Bricolage Grotesque',system-ui,sans-serif;color:#e8b84f");
console.log("%cTe uiți în bucătărie, șefu'? Aici se gătește în Rust, fără framework-uri și fără invidie.\nScrie nasul() și vezi ce-ți aduce ospătarul.",
"font:600 13px 'Bricolage Grotesque',system-ui,sans-serif;color:#f4efe6;background:#15120e;padding:6px 10px;border-left:3px solid #e8b84f");
}catch(e){}
window.nasul=function(){found(14);return "Respect, programatorule. Masa 1 e a ta, nota e pe casă."};

/* 13. Lost guests */
if(d.querySelector("[data-egg404]"))found(13);

/* 12. Copying is allowed; we only say something */
var lastCopy=0;
d.addEventListener("copy",function(){var now=Date.now();if(now-lastCopy<4000)return;lastCopy=now;
toast("Copiezi de la noi? Măcar dă o dedicație.");found(12)});

/* 6. The title calls you back */
var away=false,backT=0;
d.addEventListener("visibilitychange",function(){
if(d.hidden){clearTimeout(backT);away=true;d.title="Nu pleca, vine dedicația!"}
else if(away){away=false;d.title="Bine ai revenit, valoare";found(6);backT=setTimeout(function(){d.title=baseTitle},3000)}});

/* 7. A minute with no move: the waiter, once per visit; any input sends him away */
var lastAct=Date.now(),waiter=null,waited=false;
function act(){lastAct=Date.now();if(waiter){waiter.remove();waiter=null}}
["pointermove","pointerdown","keydown","wheel","scroll","touchstart"].forEach(function(t){addEventListener(t,act,{passive:true})});
var idleT=setInterval(function(){
if(waited){clearInterval(idleT);return}
if(d.hidden){lastAct=Date.now();return}
if(Date.now()-lastAct>=60000){waited=true;waiter=el("p","ospatar","Ce faci, șefu', ai adormit la masă?");
waiter.setAttribute("role","status");body.appendChild(waiter);found(7)}},2000);

var landing=!!$("tagline");
if(!landing)return;

/* Rare lines in the crawl: about one page load in five gets one of these */
var RARE=["Pentru cine citește bara asta până la capăt: ai răbdare de naș, respect",
"Nașul anunță: masa 3 a plătit toată seara, nu mai întrebați",
"Dedicație de la ospătar pentru cine lasă farfuria curată",
"Salutăm bucătăria, fără voi nu e chef",
"Pentru vecinul de la 4: știm că bați în țeavă, dăm mai tare"];
if(Math.random()<.2){var line=RARE[Math.floor(Math.random()*RARE.length)],lists=d.querySelectorAll(".ticker-track ul");
var at=Math.floor(Math.random()*((lists[0]&&lists[0].children.length)||1));
for(var i=0;i<lists.length;i++){var li=el("li","rare",line);lists[i].insertBefore(li,lists[i].children[at]||null)}}

/* 15. The tagline changes on click; reading every one is an egg */
var TAG=["Manele non-stop, direct pe Discord. Fără reclame, fără pauze, fără invidie.",
"Muzică de masa întâi, la prețul unui click.",
"Aici nu se închide. Ospătarul doarme în picioare.",
"Botul care nu cere bacșiș, dar primește respect.",
"Tu aduci gașca, noi aducem atmosfera.",
"Volumul e la tine, valoarea e la noi.",
"Se cântă pentru toată lumea, se dedică doar cui merită.",
"Invidioșii au playlist. Tu ai local."];
var tag=$("tagline"),ti=0,seen=1;
tag.addEventListener("click",function(){ti=(ti+1)%TAG.length;tag.textContent=TAG[ti];if(++seen===TAG.length)found(15)});

/* 11. Night owls */
var h=new Date().getHours(),night=$("night");
if(night&&h>=0&&h<5){night.hidden=false;found(11)}

/* 10. Yes, it is live */
var live=$("live");
if(live)live.addEventListener("click",function(){toast("Da, e live. Nu e casetă.");found(10)});

/* 3. Seven clicks on the album art: the record spins */
var logo=$("logo"),clicks=0,clickT=0,quip=null;
if(logo)logo.addEventListener("click",function(){
clearTimeout(clickT);clickT=setTimeout(function(){clicks=0},1500);
if(++clicks<7)return;clicks=0;
if(!reduce){logo.classList.remove("spin");void logo.offsetWidth;logo.classList.add("spin")}
if(quip)quip.remove();
quip=el("p","quip","Nu mai trage de lanț, e de 3 kile");quip.setAttribute("role","status");
var h1=d.querySelector(".station h1");h1.parentNode.insertBefore(quip,h1.nextSibling);
var q=quip;setTimeout(function(){q.remove();if(quip===q)quip=null},4000);found(3)});
if(logo)logo.addEventListener("animationend",function(){logo.classList.remove("spin")});

/* 8. The bill: a receipt prints under the menu; "Am plătit" tears it off */
var bill=$("bill"),bon=null;
if(bill)bill.addEventListener("click",function(){
if(bon){bon.remove();bon=null;bill.setAttribute("aria-expanded","false");return}
bon=el("div","bon");bon.setAttribute("role","region");bon.setAttribute("aria-label","Bonul mesei");
bon.appendChild(el("h3",null,"Localul DaVinci FM"));
bon.appendChild(el("p","bon-sub",new Date().toLocaleString("ro-RO",{dateStyle:"short",timeStyle:"short"})+", masa ta"));
var ul=el("ul");
[["Ciorbă de burtă","0 lei"],["Dedicație pentru vecini","0 lei"],["Manele toată noaptea","0 lei"],
["Privit lanțul de aur","0 lei"],["Volum până la 150","0 lei"],["Respect","nu se vinde"]].forEach(function(r){
var li=el("li");li.appendChild(el("span",null,r[0]));li.appendChild(el("span",null,r[1]));ul.appendChild(li)});
bon.appendChild(ul);
var tot=el("p","total");tot.appendChild(el("span",null,"Total"));tot.appendChild(el("span",null,"0 lei"));bon.appendChild(tot);
bon.appendChild(el("p","bon-note","Bacșișul se dă în respect"));
var paid=el("button",null,"Am plătit");paid.type="button";
/* Paying: a red ACHITAT stamp slams on the bill, the waiter thanks you, the bill is torn off */
paid.addEventListener("click",function(){
var b=bon;if(!b||b.classList.contains("paid"))return;
paid.disabled=true;b.classList.add("paid");
b.appendChild(el("p","bon-stamp","Achitat"));
var thanks=["Mulțumim, șefu'! Restul de 0 lei îl păstrați.","Sărut mâna! Vă mai așteptăm la masa asta.","Ospătarul se înclină. Plecați cu respect, veniți cu prieteni."];
toast(thanks[Math.floor(Math.random()*thanks.length)],null,4200);
setTimeout(function(){b.classList.add("torn");
setTimeout(function(){if(bon===b){b.remove();bon=null;bill.setAttribute("aria-expanded","false");bill.focus()}},650)},1500)});
bon.appendChild(paid);
var line=$("bill-line");line.parentNode.insertBefore(bon,line.nextSibling);bill.setAttribute("aria-expanded","true");found(8)});

/* 9. Double click on "Meniu VIP": the dishes that are not on the menu */
var menuH=$("menu-h"),secret=null;
if(menuH)menuH.addEventListener("dblclick",function(){
if(secret){secret.remove();secret=null;return}
var s=el("div","secret");s.setAttribute("role","region");s.setAttribute("aria-label","Meniul secret");
s.appendChild(el("h3",null,"Meniul secret"));
s.appendChild(el("p","secret-note","Atenție: astea nu sunt comenzi adevărate. Botul nu le știe, doar ospătarul."));
var dl=el("dl");
[["/ciorba","Momentan doar pe site."],["/mici","Cu muștar și cu răbdare. Grătarul e în reparații."],
["/sampanie","Doar la masa nașului, și doar dacă plătește finul."],["/bacsis","Se dă în respect, nu în lei."],
["/lant","De 3 kile. Nu se împrumută, nici pentru poze."],["/invidie","Scoasă din meniu. Nu mai avea nimeni nevoie."]].forEach(function(r){
var row=el("div"),dt=el("dt");dt.appendChild(el("code",null,r[0]));row.appendChild(dt);row.appendChild(el("dd",null,r[1]));dl.appendChild(row)});
s.appendChild(dl);secret=s;
var at=$("bill-line");at.parentNode.insertBefore(s,at);found(9)});

/* Cars: 2 typed, 4 golden, 5 ten tips in a session */
function car(name){
if(!(window.dfmCar&&window.dfmCar(name)))toast("A trecut, dar nu se vede: ai animațiile oprite sau ecranul e prea mic.");
found(2)}
d.addEventListener("dfm:tip",function(e){
if(e.detail&&e.detail.gold)found(4);
var n=(parseInt(load("dfm-bacsis",true),10)||0)+1;save("dfm-bacsis",String(n),true);
if(n===10){var p=el("div","politie");p.setAttribute("aria-hidden","true");body.appendChild(p);
setTimeout(function(){p.remove()},4200);toast("Poliția. Actele la control, șefu'",null,4200);found(5)}});

/* 1. Wedding mode, about eight seconds */
var party=false;
function nunta(){
if(party)return;party=true;found(1);
var layer=el("div","nunta");layer.setAttribute("aria-hidden","true");
if(!reduce){["s1","s2","s3"].forEach(function(c){layer.appendChild(el("i","spot "+c))});
for(var i=0;i<70;i++){var c=el("i","confeti");c.style.left=Math.random()*100+"%";
c.style.setProperty("--t",(2.2+Math.random()*2.4).toFixed(2)+"s");c.style.setProperty("--d",(-Math.random()*3).toFixed(2)+"s");
c.style.setProperty("--x",((Math.random()-.5)*160).toFixed(0)+"px");c.style.setProperty("--r",((Math.random()-.5)*1440).toFixed(0)+"deg");
layer.appendChild(c)}}
var banner=el("p","nunta-banner","Mod nuntă activat. Nașii la masa 1.");banner.setAttribute("role","status");
body.appendChild(layer);body.appendChild(banner);
setTimeout(function(){layer.remove();banner.remove();party=false},8000)}

/* Typed words, anywhere but in a field */
var typed="";
d.addEventListener("keydown",function(e){
var t=e.target,tn=t&&t.tagName;
if(e.ctrlKey||e.metaKey||e.altKey||!e.key||e.key.length!==1)return;
if(tn==="INPUT"||tn==="TEXTAREA"||tn==="SELECT"||(t&&t.isContentEditable))return;
typed=(typed+e.key.toLowerCase()).slice(-12);
if(/manele$/.test(typed)){typed="";nunta()}
else if(/(bmw|e60)$/.test(typed)){typed="";car("e60")}
else if(/e39$/.test(typed)){typed="";car("e39")}
else if(/golf$/.test(typed)){typed="";car("golf")}});
})();
