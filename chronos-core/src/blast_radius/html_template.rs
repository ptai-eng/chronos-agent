//! # Hardened Offline HTML5/SVG Template Shell
//!
//! Static CSS and zero-`innerHTML` vanilla JavaScript shell shared by:
//! - `chronos export --html` (repository architecture topology)
//! - `chronos diff --format html` / `--html-out` (PR diff blast-radius report)
//! - `visualizer::generate_html_dashboard` (single-symbol blast-radius compatibility wrapper)
//!
//! Security invariants:
//! - Strict CSP (`default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'; img-src data:;`)
//! - Zero CDN / external URLs
//! - Zero `innerHTML` / `outerHTML` / `insertAdjacentHTML` / `document.write` / `eval`

/// Strict offline Content Security Policy blocking all external network loads.
pub const STRICT_CSP: &str =
    "default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'; img-src data:;";

/// Editorial dark-tech stylesheet (self-contained, system monospace stack, zero webfont requests).
pub const REPORT_CSS: &str = r#":root{
  --bg:#0b0d12;--surface:#131722;--surface2:#1a2030;--border:#263047;
  --text:#e8edf7;--muted:#8d9ab3;--accent:#38bdf8;
  --critical:#ff453a;--high:#ff9f0a;--medium:#ffd60a;--safe:#30d158;
  --font:ui-monospace,'SFMono-Regular','JetBrains Mono','Cascadia Code',Consolas,monospace;
}
*{box-sizing:border-box;margin:0;padding:0}
body{background:var(--bg);color:var(--text);font-family:var(--font);font-size:13px;line-height:1.45;padding:20px;min-height:100vh}
.wrap{max-width:1440px;margin:0 auto}
header{border-left:4px solid var(--accent);padding:6px 0 6px 16px;margin-bottom:20px;display:flex;justify-content:space-between;align-items:flex-start;gap:16px;flex-wrap:wrap}
header[data-risk="CRITICAL"]{border-left-color:var(--critical)}
header[data-risk="HIGH"]{border-left-color:var(--high)}
header[data-risk="MEDIUM"]{border-left-color:var(--medium)}
header[data-risk="SAFE"]{border-left-color:var(--safe)}
.badge{display:inline-block;padding:3px 9px;border-radius:4px;font-weight:700;font-size:11px;letter-spacing:.08em;background:var(--accent);color:#081018;margin-bottom:6px}
.badge[data-risk="CRITICAL"]{background:var(--critical);color:#fff}
.badge[data-risk="HIGH"]{background:var(--high);color:#090b10}
.badge[data-risk="MEDIUM"]{background:var(--medium);color:#090b10}
.badge[data-risk="SAFE"]{background:var(--safe);color:#07140b}
h1{font-size:20px;font-weight:800;margin-bottom:4px}
.sub{color:var(--muted);font-size:12px;word-break:break-word}
.banner{padding:10px 14px;border-radius:6px;margin-bottom:14px;font-size:12px;font-weight:600;border:1px solid var(--border);background:var(--surface2)}
.banner.warn{border-color:var(--high);color:var(--high);background:#2a1b08}
.banner.err{border-color:var(--critical);color:var(--critical);background:#2d0e12}
.kpis{display:grid;grid-template-columns:repeat(auto-fit,minmax(145px,1fr));gap:10px;margin-bottom:18px}
.kpi{background:var(--surface);border:1px solid var(--border);border-radius:8px;padding:12px 14px}
.kpi .val{font-size:24px;font-weight:800;line-height:1.1;color:var(--text)}
.kpi .lbl{font-size:10px;color:var(--muted);text-transform:uppercase;letter-spacing:.08em;margin-top:4px}
.toolbar{display:flex;gap:8px;flex-wrap:wrap;align-items:center;margin-bottom:14px}
.search{flex:1;min-width:220px;background:var(--surface);color:var(--text);border:1px solid var(--border);border-radius:6px;padding:8px 11px;font-family:var(--font);font-size:12px}
.pill{background:var(--surface);color:var(--muted);border:1px solid var(--border);border-radius:999px;padding:5px 11px;font-family:var(--font);font-size:11px;cursor:pointer}
.pill.active{background:var(--accent);color:#06121b;border-color:var(--accent);font-weight:700}
.grid-main{display:grid;grid-template-columns:minmax(0,1.65fr) minmax(290px,0.85fr);gap:14px;margin-bottom:18px}
@media(max-width:960px){.grid-main{grid-template-columns:1fr}}
.card{background:var(--surface);border:1px solid var(--border);border-radius:8px;overflow:hidden;margin-bottom:16px}
.card-h{display:flex;justify-content:space-between;align-items:center;padding:10px 14px;border-bottom:1px solid var(--border);background:var(--surface2)}
.card-h h2{font-size:11px;text-transform:uppercase;letter-spacing:.1em;color:var(--muted)}
.card-b{padding:12px 14px;overflow-x:auto}
.graph-box{position:relative;height:430px;background:#090c11;overflow:hidden}
svg.graph{width:100%;height:100%;display:block}
.g-controls{display:flex;gap:6px}
.g-btn{background:var(--surface);color:var(--text);border:1px solid var(--border);border-radius:4px;padding:2px 8px;font-family:var(--font);font-size:11px;cursor:pointer}
.inspector-kv{display:grid;grid-template-columns:110px 1fr;gap:6px 10px;font-size:12px}
.inspector-kv .k{color:var(--muted)}
.inspector-kv .v{word-break:break-word}
table{width:100%;border-collapse:collapse;font-size:12px}
th{text-align:left;font-size:10px;text-transform:uppercase;letter-spacing:.08em;color:var(--muted);padding:7px 8px;border-bottom:1px solid var(--border)}
td{padding:7px 8px;border-bottom:1px solid #1d2536;vertical-align:top;word-break:break-word}
tr:hover td{background:#182032}
.tag{display:inline-block;padding:2px 7px;border-radius:4px;font-size:10px;font-weight:700;letter-spacing:.04em}
.tag.err,.tag.CRITICAL{background:#3a1216;color:var(--critical);border:1px solid var(--critical)}
.tag.warn,.tag.HIGH{background:#33200a;color:var(--high);border:1px solid var(--high)}
.tag.note,.tag.MEDIUM{background:#302a09;color:var(--medium);border:1px solid var(--medium)}
.tag.SAFE,.tag.info{background:#0f2b18;color:var(--safe);border:1px solid var(--safe)}
.chips{display:flex;flex-wrap:wrap;gap:6px}
.chip{background:#122033;border:1px solid #244061;color:#7dd3fc;padding:3px 9px;border-radius:4px;font-size:11px}
.muted{color:var(--muted);font-style:italic}
footer{margin-top:20px;text-align:center;color:var(--muted);font-size:11px}
"#;

/// Zero-`innerHTML` vanilla JavaScript renderer for offline architecture, diff, and blast-radius views.
pub const REPORT_JS: &str = r#"(function(){
'use strict';
var rawEl=document.getElementById('chronos-data');
if(!rawEl)return;
var data=JSON.parse(rawEl.textContent||'{}');
var root=document.getElementById('app');
var SVG_NS='http://www.w3.org/2000/svg';
var RISK_COLORS=['#30d158','#ffd60a','#ff9f0a','#ff453a'];
var KIND_LABELS=['File','Class','Function','ApiRoute','Type','TestCase'];
var CLUSTER_COLORS=['#38bdf8','#a78bfa','#34d399','#fbbf24','#f472b6','#60a5fa','#fb923c','#2dd4bf'];

function el(tag,cls,txt){
  var n=document.createElement(tag);
  if(cls)n.className=cls;
  if(txt!==undefined&&txt!==null)n.textContent=String(txt);
  return n;
}
function svgEl(tag,attrs){
  var n=document.createElementNS(SVG_NS,tag);
  if(attrs){
    var ks=Object.keys(attrs);
    for(var i=0;i<ks.length;i++)n.setAttribute(ks[i],String(attrs[ks[i]]));
  }
  return n;
}
function clear(node){while(node.firstChild)node.removeChild(node.firstChild);}

var wrap=el('div','wrap');
root.appendChild(wrap);

// Header
var hdr=el('header');
var risk=data.risk||'SAFE';
hdr.setAttribute('data-risk',risk);
var hLeft=el('div');
var badge=el('div','badge','CHRONOS-AGENT — '+(data.mode_label||data.mode||'REPORT')+' ['+risk+']');
badge.setAttribute('data-risk',risk);
hLeft.appendChild(badge);
hLeft.appendChild(el('h1','',data.title||'CHRONOS Report'));
hLeft.appendChild(el('p','sub',data.subtitle||''));
hdr.appendChild(hLeft);
wrap.appendChild(hdr);

// Alerts & Compaction Banners
if(Array.isArray(data.banners)){
  for(var b=0;b<data.banners.length;b++){
    var bn=data.banners[b];
    wrap.appendChild(el('div','banner '+(bn.level||'warn'),bn.text||''));
  }
}

// KPI Grid
var kpis=el('div','kpis');
var kList=Array.isArray(data.kpis)?data.kpis:[];
for(var k=0;k<kList.length;k++){
  var c=el('div','kpi');
  c.appendChild(el('div','val',kList[k].value));
  c.appendChild(el('div','lbl',kList[k].label));
  kpis.appendChild(c);
}
wrap.appendChild(kpis);

// Search & Filter Toolbar
var state={query:'',filter:'ALL',zoom:1,selected:null};
var bar=el('div','toolbar');
var searchInput=el('input','search');
searchInput.type='search';
searchInput.placeholder='Filter symbols, files, rules, routes...';
bar.appendChild(searchInput);

var filters=Array.isArray(data.filters)&&data.filters.length?data.filters:['ALL'];
var pillBtns=[];
for(var f=0;f<filters.length;f++){
  (function(fv){
    var p=el('button','pill'+(fv==='ALL'?' active':''),fv);
    p.type='button';
    p.addEventListener('click',function(){
      state.filter=fv;
      for(var j=0;j<pillBtns.length;j++)pillBtns[j].classList.toggle('active',pillBtns[j].textContent===fv);
      renderAll();
    });
    pillBtns.push(p);
    bar.appendChild(p);
  })(filters[f]);
}
wrap.appendChild(bar);

// Main Split: SVG Graph + Inspector
var split=el('div','grid-main');
var graphCard=el('section','card');
var gh=el('div','card-h');
gh.appendChild(el('h2','','Interactive Topology Graph'));
var gCtrls=el('div','g-controls');
var bOut=el('button','g-btn','-');
var bReset=el('button','g-btn','100%');
var bIn=el('button','g-btn','+');
bOut.type=bReset.type=bIn.type='button';
gCtrls.appendChild(bOut);gCtrls.appendChild(bReset);gCtrls.appendChild(bIn);
gh.appendChild(gCtrls);
graphCard.appendChild(gh);
var gBox=el('div','graph-box');
var svg=svgEl('svg',{'class':'graph','viewBox':'0 0 900 430'});
gBox.appendChild(svg);
graphCard.appendChild(gBox);
split.appendChild(graphCard);

var inspCard=el('section','card');
var ih=el('div','card-h');
ih.appendChild(el('h2','','Node Inspector'));
inspCard.appendChild(ih);
var inspBody=el('div','card-b');
inspCard.appendChild(inspBody);
split.appendChild(inspCard);
wrap.appendChild(split);

// Dynamic Sections Container
var sectionsHost=el('div');
wrap.appendChild(sectionsHost);

var nodes=Array.isArray(data.nodes)?data.nodes:[];
var edges=Array.isArray(data.edges)?data.edges:[];

// Precompute deterministic layout positions grouped by ring/cluster
var pos=[];
(function computeLayout(){
  var count=Math.min(nodes.length,220);
  var cx=450,cy=215;
  var groups={};
  for(var i=0;i<count;i++){
    var g=nodes[i].c||0;
    if(!groups[g])groups[g]=[];
    groups[g].push(i);
  }
  var gKeys=Object.keys(groups);
  var gCount=Math.max(gKeys.length,1);
  for(var gi=0;gi<gKeys.length;gi++){
    var list=groups[gKeys[gi]];
    var gAng=(2*Math.PI*gi)/gCount;
    var gx=gCount===1?cx:cx+Math.cos(gAng)*210;
    var gy=gCount===1?cy:cy+Math.sin(gAng)*115;
    var r=Math.min(115,32+Math.sqrt(list.length)*16);
    for(var j=0;j<list.length;j++){
      var a=(2*Math.PI*j)/Math.max(list.length,1);
      var ring=list.length>1?(r*(0.45+0.55*((j%3)/2))):0;
      pos[list[j]]={x:gx+Math.cos(a)*ring,y:gy+Math.sin(a)*ring};
    }
  }
})();

function renderInspector(node){
  clear(inspBody);
  if(!node){
    inspBody.appendChild(el('p','muted','Click any node in the topology graph to inspect its 5D metrics, file location, and risk signals.'));
    return;
  }
  var kv=el('div','inspector-kv');
  var rows=[
    ['Symbol',node.n],
    ['Kind',KIND_LABELS[node.k]||'Symbol'],
    ['File',node.f+':'+(node.l||1)],
    ['Risk',['SAFE','MEDIUM','HIGH','CRITICAL'][node.r||0]],
    ['PageRank',Number(node.pr||0).toFixed(4)],
    ['Fan-In / Out',String(node.fi||0)+' / '+String(node.fo||0)],
    ['Complexity',String(node.cc||0)],
    ['Loop Depth',String(node.ld||0)]
  ];
  for(var i=0;i<rows.length;i++){
    kv.appendChild(el('div','k',rows[i][0]));
    kv.appendChild(el('div','v',rows[i][1]));
  }
  inspBody.appendChild(kv);
}

function renderGraph(){
  clear(svg);
  var q=state.query.toLowerCase();
  var w=900/state.zoom,h=430/state.zoom;
  var vx=(900-w)/2,vy=(430-h)/2;
  svg.setAttribute('viewBox',vx.toFixed(1)+' '+vy.toFixed(1)+' '+w.toFixed(1)+' '+h.toFixed(1));
  var cap=Math.min(nodes.length,220);
  if(cap===0){
    var t=svgEl('text',{x:450,y:215,'text-anchor':'middle',fill:'#8d9ab3','font-size':13});
    t.textContent='No graph nodes in this report.';
    svg.appendChild(t);
    return;
  }
  var vis={};
  for(var i=0;i<cap;i++){
    var nd=nodes[i];
    var hay=(nd.n+' '+nd.f).toLowerCase();
    vis[i]=(!q||hay.indexOf(q)!==-1);
  }
  var eCap=Math.min(edges.length,900);
  for(var e=0;e<eCap;e++){
    var ed=edges[e];
    if(ed[0]>=cap||ed[1]>=cap)continue;
    if(!vis[ed[0]]&&!vis[ed[1]])continue;
    var p1=pos[ed[0]],p2=pos[ed[1]];
    if(!p1||!p2)continue;
    var col=ed[2]===2?'#fbbf24':(ed[2]===1?'#30d158':'#334155');
    svg.appendChild(svgEl('line',{x1:p1.x.toFixed(1),y1:p1.y.toFixed(1),x2:p2.x.toFixed(1),y2:p2.y.toFixed(1),stroke:col,'stroke-opacity':0.45,'stroke-width':1}));
  }
  for(var ni=0;ni<cap;ni++){
    (function(idx){
      var nd=nodes[idx],p=pos[idx];
      if(!p)return;
      var matched=vis[idx];
      var rad=Math.max(4,Math.min(13,4+Math.sqrt(nd.fi||0)*1.3+(nd.r||0)*1.5));
      var fill=(nd.r||0)>0?RISK_COLORS[nd.r]:CLUSTER_COLORS[(nd.c||0)%CLUSTER_COLORS.length];
      var g=svgEl('g',{cursor:'pointer',opacity:matched?'1':'0.16'});
      var circ=svgEl('circle',{cx:p.x.toFixed(1),cy:p.y.toFixed(1),r:rad.toFixed(1),fill:fill,stroke:state.selected===idx?'#ffffff':'#0b0d12','stroke-width':state.selected===idx?2:1});
      var title=svgEl('title');
      title.textContent=nd.n+' ('+nd.f+':'+(nd.l||1)+')';
      g.appendChild(title);
      g.appendChild(circ);
      if(rad>=7||state.selected===idx||cap<=35){
        var lbl=svgEl('text',{x:(p.x+rad+3).toFixed(1),y:(p.y+3).toFixed(1),fill:'#cbd5e1','font-size':9});
        lbl.textContent=nd.n.length>22?nd.n.slice(0,21)+'…':nd.n;
        g.appendChild(lbl);
      }
      g.addEventListener('click',function(){state.selected=idx;renderInspector(nd);renderGraph();});
      svg.appendChild(g);
    })(ni);
  }
}

function renderTables(){
  clear(sectionsHost);
  var q=state.query.toLowerCase();
  var flt=state.filter;
  var tables=Array.isArray(data.tables)?data.tables:[];
  for(var ti=0;ti<tables.length;ti++){
    var tbl=tables[ti];
    var sec=el('section','card');
    var sh=el('div','card-h');
    sh.appendChild(el('h2','',tbl.title||'Table'));
    sec.appendChild(sh);
    var sb=el('div','card-b');
    var rows=Array.isArray(tbl.rows)?tbl.rows:[];
    var kept=[];
    for(var r=0;r<rows.length;r++){
      var row=rows[r];
      if(flt!=='ALL'&&row.tag&&String(row.tag).toUpperCase()!==flt)continue;
      if(q){
        var txt=(row.cells||[]).join(' ').toLowerCase();
        if(txt.indexOf(q)===-1)continue;
      }
      kept.push(row);
    }
    if(kept.length===0){
      sb.appendChild(el('p','muted',tbl.empty||'No matching entries.'));
    }else{
      var t=el('table');
      var thead=el('thead');
      var trH=el('tr');
      var cols=tbl.columns||[];
      for(var c=0;c<cols.length;c++)trH.appendChild(el('th','',cols[c]));
      thead.appendChild(trH);
      t.appendChild(thead);
      var tbody=el('tbody');
      for(var ri=0;ri<kept.length;ri++){
        var tr=el('tr');
        var cells=kept[ri].cells||[];
        for(var ci=0;ci<cells.length;ci++){
          var td=el('td');
          if(ci===0&&kept[ri].badge_cls){
            td.appendChild(el('span','tag '+kept[ri].badge_cls,cells[ci]));
          }else{
            td.textContent=String(cells[ci]);
          }
          tr.appendChild(td);
        }
        tbody.appendChild(tr);
      }
      t.appendChild(tbody);
      sb.appendChild(t);
    }
    sec.appendChild(sb);
    sectionsHost.appendChild(sec);
  }

  if(Array.isArray(data.chips)&&data.chips.length){
    var cs=el('section','card');
    var ch=el('div','card-h');
    ch.appendChild(el('h2','',data.chips_title||'API Routes & Surfaces'));
    cs.appendChild(ch);
    var cb=el('div','card-b');
    var box=el('div','chips');
    for(var i=0;i<data.chips.length;i++){
      if(q&&String(data.chips[i]).toLowerCase().indexOf(q)===-1)continue;
      box.appendChild(el('span','chip',data.chips[i]));
    }
    cb.appendChild(box);
    cs.appendChild(cb);
    sectionsHost.appendChild(cs);
  }
}

function renderAll(){renderGraph();renderTables();}
searchInput.addEventListener('input',function(){state.query=searchInput.value||'';renderAll();});
bIn.addEventListener('click',function(){state.zoom=Math.min(3.5,state.zoom*1.25);renderGraph();});
bOut.addEventListener('click',function(){state.zoom=Math.max(0.6,state.zoom/1.25);renderGraph();});
bReset.addEventListener('click',function(){state.zoom=1;renderGraph();});

if(nodes.length>0){state.selected=0;renderInspector(nodes[0]);}else{renderInspector(null);}
renderAll();

var ft=el('footer','','CHRONOS-AGENT Offline 5D Knowledge Graph Report — Zero CDN, Strict CSP');
wrap.appendChild(ft);
})();"#;
