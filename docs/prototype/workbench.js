'use strict';
const $=(s,root=document)=>root.querySelector(s), $$=(s,root=document)=>[...root.querySelectorAll(s)];
const esc=v=>String(v??'').replace(/[&<>"']/g,c=>({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;'}[c]));
function ico(name,size=17){
  if(!paths[name])console.warn('Missing icon',name);
  return `<svg class="i" style="--s:${size}px" viewBox="0 0 24 24" aria-hidden="true">${paths[name]||''}</svg>`;
}
function act(action,value=''){return `data-do="${action}" data-value="${esc(value)}"`}
function tip(label,key=''){return `aria-label="${esc(label)}" data-tip="${esc(label)}" data-key="${esc(key)}"`}
function iconBtn(action,icon,label,val='',key='',size=17,classes=''){
  return `<button class="icon ${classes}" ${act(action,val)} ${tip(label,key)}>${ico(icon,size)}</button>`;
}
const root=document.documentElement;
const palette=[['#b5a2ff','#7655c2'],['#86baff','#3065b4'],['#75dcca','#147868'],['#f0c484','#975a0e'],['#ff9f89','#ad4432'],['#f1a4cf','#aa3a75']];
const defaults=()=>({theme:'night',color:0,lang:'zh',font:'nerd',ui:'manrope',size:14,system:false,reduced:false,tray:true,session:true,receive:true,paste:true,clipboard:true,forward:15});
const osTheme=window.matchMedia('(prefers-color-scheme:light)');
const osMotion=window.matchMedia('(prefers-reduced-motion:reduce)');
let P=defaults();
const L=(zh,en)=>P.lang==='en'?en:zh;
function start(){
  const machines=demoMachines();
  return {machines,page:machines[1].pages[0].id,layer:null,menu:null,collapsed:$('#window').clientWidth<=820,away:false,find:false,full:false,files:demoFiles(),filter:'all',q:'',file:null,query:'',notify:null};
}
let S=start();
function reduce(){return P.reduced||osMotion.matches}
// Sample the response of a damped spring. Interruptible CSS transitions share this curve.
function spring(damping=.78,frequency=9){
  const d=Math.sqrt(1-damping*damping);
  const curve=Array.from({length:46},(_,i)=>{
    const t=frequency*i/45;
    if(i===45)return '1';
    const y=1-Math.exp(-damping*t)*(Math.cos(d*t)+damping/d*Math.sin(d*t));
    return +y.toFixed(5);
  });
  return 'linear('+curve.join(',')+')';
}
if(CSS.supports('transition-timing-function',spring())){
  root.style.setProperty('--spring',spring(.76,9));
  root.style.setProperty('--flow',spring(.97,9));
}
function motion(el,from={opacity:0,transform:'scale(.97)'},ms=365){
  if(!el||reduce())return;
  el.animate([from,{opacity:1,transform:'none'}],{duration:ms,easing:getComputedStyle(root).getPropertyValue('--spring').trim()});
}
function theme(){
  const theme=P.system?(osTheme.matches?'mist':'night'):P.theme;
  root.dataset.theme=theme;
  root.style.setProperty('--accent',palette[P.color][theme==='mist'?1:0]);
  root.style.setProperty('--fs',`${P.size}px`);
  root.style.setProperty('--code',P.font==='nerd'?'var(--mono)':'var(--system)');
  root.style.setProperty('--ui',P.ui==='manrope'?'var(--sans)':'-apple-system,BlinkMacSystemFont,"PingFang SC",system-ui,sans-serif');
  root.classList.toggle('reduced',P.reduced);
  root.lang=P.lang==='en'?'en':'zh-CN';
  dimensions();
}
osTheme.addEventListener('change',theme);
function unread(){return S.files.filter(f=>!f.read&&f.progress>=100).length}
function lightbar(){
  $('#lights').innerHTML=[['close-window','x',L('收起演示窗口','Hide demo window')],['minimize','minus',L('最小化','Minimize')],['full',S.full?'minimize-2':'maximize-2',S.full?L('退出沉浸','Exit focus view'):L('沉浸查看','Focus view')]].map(([a,i,l])=>`<button class="light" ${act(a)} ${tip(l)}>${ico(i,9)}</button>`).join('');
}
function railButton(name,icon,title,badge='',key=''){
  return `<button class="nav-action ${S.layer===name?'active':''}" ${act(name)}>${ico(icon,17)}<span class="grow">${title}</span>${badge}${key?`<kbd>${key}</kbd>`:''}</button>`;
}
function connectionBadge(m){
  if(!m.live||!m.share&&!m.forward)return '';
  const ports=[];
  if(m.share)ports.push(L('反向共享 · 远程 23670','Reverse sharing · remote 23670'));
  if(m.forward)ports.push(L('本机 6006 → 远程 6006','Local 6006 → remote 6006'));
  return `<button class="channel" ${act('tools',m.id)} ${tip(ports.join(' · '))}>${ico(ports.length>1?'arrow-right-left':m.share?'arrow-left':'arrow-right',14)}${ports.length>1?'2':''}</button>`;
}
function inactiveSection(){
  const hosts=S.machines.filter(m=>!m.local&&!m.live);
  if(!hosts.length)return '';
  return `<div class="inactive"><button class="inactive-title" ${act('inactive')} aria-expanded="${!!S.inactive}">${ico(S.inactive?'chevron-down':'chevron-right',14)}<span class="grow">${L('未连接','Disconnected')}</span>${hosts.length}</button>
    ${S.inactive?hosts.map(machineRow).join(''):''}</div>`;
}
function machineRow(m){
  return `<div class="location">
      <div class="machine ${m.open?'':'closed'}">
        <button class="main" ${act('machine',m.id)} aria-expanded="${m.open}">
          ${ico(m.local?'laptop':'server',16)}
          <span class="online"><span class="ellipsis">${esc(m.name)}</span>${!m.local&&m.live?'<span class="dot"></span>':''}</span><span class="caret">${ico('chevron-down',14)}</span>
        </button>
        ${connectionBadge(m)}
        ${iconBtn('machine-menu','ellipsis',L('设备操作','Machine actions'),m.id,'',16,'hover-action')}
      </div>
      ${m.open?m.pages.map(p=>`<div class="page ${S.page===p.id?'selected':''}">
        <button class="main" ${act('page',p.id)} aria-current="${p.id===S.page?'page':'false'}">${ico(S.page===p.id?'folder-open':'folder',16)}<span class="ellipsis">${esc(p.name)}</span></button>
        ${iconBtn('page-menu','ellipsis',L('工作页操作','Workspace actions'),p.id,'',16,'hover-action')}
      </div>`).join(''):''}
    </div>`;
}
function showSidebar(){
  const scroll=$('#locations')?.scrollTop||0;
  $('#sidebar').innerHTML=`<div class="rail-body">
    <div class="rail-head">${iconBtn('rail','panel-left',L('收起侧栏','Hide sidebar'),'','⌘B',18)}</div>
    ${railButton('switch','search',L('快速切换','Quick switch'),'','⌘ K')}
    ${railButton('inbox','inbox',L('收件箱','Inbox'),unread()?`<span class="counter">${unread()}</span>`:'')}
    <div id="locations">
      ${S.machines.filter(m=>m.local||m.live).map(machineRow).join('')}
      ${inactiveSection()}
    </div>
    <div class="rail-bottom">
      ${railButton('settings','settings',L('设置','Settings'),'','⌘ ,')}
    </div>
  </div>`;
  $('#locations').scrollTop=scroll;
  $('#sidebar').inert=S.collapsed;
}
function showTabs(){
  const w=workspace(),split=dual();
  $('#tabbar').innerHTML=`${iconBtn('rail','panel-left',L('展开侧栏','Show sidebar'),'','⌘B',18,'collapsed-action')}
    <div id="tabs" role="tablist" aria-label="${L('终端标签','Terminal tabs')}">
      ${units().map(groupTab).join('')}
    </div>
    ${iconBtn('new-tab','plus',L('新建终端','New terminal'),'','⌘T',18)}
    <div class="window-controls">
      ${iconBtn('find','search',L('查找终端内容','Find in terminal'),'','⌘F',17,'find-action')}
      ${iconBtn('split','columns-2',split?L('调整分屏','Edit split'):L('组合分屏','Create split'),'','⌘D',17,'split-action '+(split?'on':''))}
      <span class="tool-divide"></span>
      ${iconBtn('tools','panel-right',L('连接与端口','Connection tools'),'','',17,S.layer==='tools'?'on':'')}
    </div>`;
  const strip=$('#tabs'),tab=$('.tab.active');
  if(tab&&strip.scrollWidth>strip.clientWidth)strip.scrollLeft=tab.offsetLeft-strip.offsetLeft-(strip.clientWidth-tab.clientWidth)/2;
  strip.onwheel=e=>{if(strip.scrollWidth>strip.clientWidth&&Math.abs(e.deltaY)>Math.abs(e.deltaX)){strip.scrollLeft+=e.deltaY;e.preventDefault()}};
}
function showStatus(){
  const m=machine();
  $('#status').innerHTML=`<button ${act('tools')} ${tip(L('连接详情','Connection details'))}>
      <span class="dot" style="${m.live?'':'background:var(--amber)'}"></span><span class="ellipsis">${esc(m.local?L('本机','Local'):m.user+'@'+m.host)}</span>
    </button>${m.local?'':`<span class="line net">${ico('signal',14)}${m.latency} ms</span>`}
    <div class="status-side"><span>zsh</span><span id="dimensions"></span></div>`;
  dimensions();
}
function activeMode(){
  if(S.layer==='compose')return 'split';
  if(['inbox','preview','receive'].includes(S.layer))return 'inbox';
  if(['connect','progress'].includes(S.layer))return 'connect';
  if(S.layer==='settings')return 'settings';
  return dual()&&!groupOf().zoom?'split':'work';
}
function moveIndicator(){
  const node=$('.modes .chosen'),i=$('.mode-indicator');
  if(!node||!i)return;
  i.style.width=node.offsetWidth+'px';
  i.style.transform='translateX('+node.offsetLeft+'px)';
}
function guide(rebuild=false){
  if(rebuild||!$('.modes')){
    $('#guide').innerHTML=`<div class="signature"><strong>Retty</strong><span>${L('交互设计稿','Interactive study')}</span></div>
      <nav class="modes" aria-label="${L('设计稿场景','Design scenes')}"><i class="mode-indicator"></i>${[
        ['work','square-terminal',L('终端','Terminal')],['split','columns-2',L('分屏','Split')],['inbox','inbox',L('收件箱','Inbox')],
        ['connect','server',L('连接','Connect')],['settings','sliders-horizontal',L('设置','Settings')]
      ].map(([id,i,title])=>`<button ${act('scene',id)}>${ico(i,16)}${title}</button>`).join('')}</nav>
      <div class="guide-actions">${P.tray?iconBtn('tray-menu','square-terminal',L('状态栏菜单预览','Menu bar preview'),'status','',18):''}${iconBtn('about','info',L('设计说明与操作提示','Design notes & tips'),'','?',18)}${iconBtn('reset-demo','rotate-ccw',L('重置演示','Reset demo'),'','',17,'reset-guide')}${iconBtn('full','maximize',L('沉浸查看','Focus view'),'','',17,'expand-guide')}</div>`;
  }
  for(const b of $$('.modes button')){
    b.classList.toggle('chosen',b.dataset.value===activeMode());
    b.setAttribute('aria-pressed',b.dataset.value===activeMode()?'true':'false');
  }
  moveIndicator();
}
function narrow(){return $('#window').clientWidth<=820}
function refresh(){
  theme();lightbar();
  $('#workbench').classList.toggle('collapsed',S.collapsed);
  showSidebar();showTabs();showStatus();showPanes();guide();
  if(!S.collapsed&&narrow())$('#desk').inert=true;
  else $('#desk').inert=false;
}
function flipRail(){
  S.collapsed=!S.collapsed;
  $('#workbench').classList.toggle('collapsed',S.collapsed);
  $('#sidebar').inert=S.collapsed;
  $('#desk').inert=!S.collapsed&&narrow();
  if(!S.collapsed)$('#locations .selected')?.scrollIntoView({block:'nearest'});
  else focusShell();
}
function focusPane(id){
  const w=workspace();w.active=id;
  if(groupOf(id))groupOf(id).focus=id;
  for(const pane of $$('.pane'))pane.classList.toggle('focused',pane.dataset.id===id);
  showTabs();dimensions();
}
function chooseTab(id){
  const w=workspace();
  if(!current(id))return;
  if(groupOf(id))groupOf(id).focus=id;
  w.active=id;hideFind();
  showTabs();showPanes();guide();focusShell();
}
function closeTab(id){
  const w=workspace(),idx=w.tabs.findIndex(t=>t.id===id);if(idx===-1)return;
  const [closed]=w.tabs.splice(idx,1);
  const g=groupOf(id);
  if(g) {
    g.members=g.members.filter(t=>t!==id);g.sizes={};
    if(g.focus===id)g.focus=g.members[0];
    if(g.members.length<2)w.groups=w.groups.filter(it=>it!==g);
  }
  if(w.active===id)w.active=g?.focus||w.tabs[Math.min(idx,w.tabs.length-1)]?.id;
  if(!w.tabs.length){w.tabs=[shell('zsh',w.dir)];w.active=w.tabs[0].id}
  S.lastClosed={closed,idx,workspace:w.id};chooseTab(w.active);
  notice(L('已关闭 ','Closed ')+closed.title,'undo',L('撤销','Undo'),'rotate-ccw',3900);
}
function selectPage(id){
  const m=machine(id);if(!m)return;
  if(!m.live){beginConnection(m,false,id);return}
  S.page=id;m.open=true;
  if(narrow())S.collapsed=true;
  hideFind();refresh();focusShell();
  motion($('#panes'),{opacity:.45,transform:'translateY(4px)'},215);
}
function newPage(mid,name){
  const m=S.machines.find(m=>m.id===mid);
  const page=folder(name||L('新工作页','New workspace'),'~');
  m.pages.push(page);m.open=true;
  selectPage(page.id);
  $('#locations .selected')?.scrollIntoView({block:'nearest'});
}
function setFull(){
  S.full=!S.full;
  document.body.classList.toggle('full',S.full);
  lightbar();motion($('#window'),{transform:'scale(.975)',opacity:.94},430);
  moveIndicator();focusShell();
}
function minimize(){
  if(S.full)setFull();
  S.away=true;
  $('#restore').innerHTML=`<button ${act('restore')}>${ico('square-terminal',21)}${L('返回 Retty','Return to Retty')}</button>`;
  document.body.classList.add('away');
  motion($('#restore button'));$('#restore button').focus();
}
function restore(){if(!S.away)return;S.away=false;document.body.classList.remove('away');refresh();focusShell()}
function scene(name){
  restore();
  if(S.layer)closeLayer(false);
  hideMenu();hideFind();
  if(name==='work'){
    if(groupOf()){
      const standalone=workspace().tabs.find(t=>!groupOf(t.id));
      if(standalone)chooseTab(standalone.id);
      else { groupOf().zoom=true;showPanes() }
    }
    if(narrow())S.collapsed=true;refresh();focusShell();
  }else if(name==='split'){
    split();
  }else openLayer(name);
}
function resetDemo(){
  stopTransfer();clearTimeout(connectTimer);clearTimeout(noticeTimer);
  if(S.layer)closeLayer(false);
  hideMenu();hideFind();
  $('#notices').innerHTML='';document.body.classList.remove('away','full');
  P=defaults();S=start();
  guide(true);refresh();focusShell();notice(L('已恢复初始场景','Demo reset'));
}

function perform(a,v='',node){
  if(a.endsWith('-menu')){menuFor(a,v,node);return}
  hideMenu();hideTip();
  const w=workspace();
  switch(a){
    case 'scene':scene(v);break;
    case 'full':restore();setFull();break;
    case 'minimize':case 'close-window':minimize();break;
    case 'restore':restore();break;
    case 'reset-demo':resetDemo();break;
    case 'rail':flipRail();break;
    case 'inactive':S.inactive=!S.inactive;showSidebar();break;
    case 'manage-server':{
      const m=S.machines.find(h=>h.id===v);if(!m)break;
      if(m.live)openLayer('tools',m.id);
      else selectPage(m.pages[0].id);
      break;
    }
    case 'remove-file':{
      S.files=S.files.filter(f=>f.id!==v);
      if(S.layer==='preview')openLayer('inbox');
      else {showSidebar();renderLayer(false)}
      notice(L('已移除演示副本','Demo copy removed'));break;
    }
    case 'copy-file':case 'save-file':
    case 'reveal-file':case 'open-file':case 'choose-app':{
      const file=S.files.find(f=>f.id===v);if(!file)break;
      file.read=true;showSidebar();
      if(S.layer==='inbox')renderLayer(false);
      if(a==='copy-file'){copyText('~/.config/retty/inbox/'+file.id+'/files/'+file.name);break}
      const where=a==='save-file'?L('另存为','Save as'):a==='reveal-file'?'Finder':a==='choose-app'?node.textContent.trim():L('默认应用','Default app');
      notice(L('演示 · ','Demo · ')+where+' · '+file.name);break;
    }
    case 'switch':case 'settings':case 'inbox':case 'receive':case 'tools':case 'connect':case 'preview':case 'about':
      restore();openLayer(a,v);break;
    case 'back':openLayer(v);break;
    case 'dismiss':dismiss();break;
    case 'new-tab':{
      const t=shell('zsh',current().cwd);w.tabs.push(t);chooseTab(t.id);
      motion($('.tab.active'),{opacity:.4,transform:'translateX(-10px) scale(.92)'},320);focusShell(true);break;
    }
    case 'close-tab':closeTab(v);break;
    case 'undo':{
      const prev=S.lastClosed;if(!prev)break;
      if(S.page!==prev.workspace)selectPage(prev.workspace);
      workspace().tabs.splice(prev.idx,0,prev.closed);
      S.lastClosed=null;clearNotice();chooseTab(prev.closed.id);break;
    }
    case 'only':onlyPane(v);break;
    case 'dissolve':dissolve(v);break;
    case 'pick-tab':updatePicker(v);break;
    case 'pick-layout':updatePicker(v,true);break;
    case 'add-pick':addPick();break;
    case 'apply-split':applySplit();break;
    case 'tab':chooseTab(v);break;
    case 'focus-pane':focusPane(v);focusShell();break;
    case 'split':split();break;
    case 'machine':{
      const m=S.machines.find(m=>m.id===v);m.open=!m.open;showSidebar();
      if(m.open)motion($('[data-value="'+v+'"]').closest('.location').querySelector('.page'),{opacity:.2,transform:'translateY(-5px)'},260);
      break;
    }
    case 'page':selectPage(v);break;
    case 'make-page':case 'rename':
      S.renameId=a==='rename'?v:null;S.targetId=a==='make-page'?v:null;openLayer('rename');break;
    case 'save-page':{
      const name=$('#page-name').value.trim();if(!name){$('#page-name').focus();break}
      if(S.renameId)machine(S.renameId).pages.find(p=>p.id===S.renameId).name=name;
      closeLayer();if(S.targetId)newPage(S.targetId,name);break;
    }
    case 'add-here':selectPage(v);if(!S.layer)perform('new-tab');break;
    case 'jump':
      closeLayer(false);if(machine(v))selectPage(v);else perform(v);break;
    case 'prefs-tab':S.prefTab=v;renderLayer(false);break;
    case 'theme':P.system=false;P.theme=v;changePrefs();break;
    case 'accent':P.color=Number(v);changePrefs();break;
    case 'fontsize':P.size=Math.max(10,Math.min(24,P.size+Number(v)));changePrefs();break;
    case 'save-settings':closeLayer(true,true);break;
    case 'default-appearance':{
      const base=defaults();for(const field of ['theme','color','system','font','ui','size'])P[field]=base[field];
      changePrefs();break;
    }
    case 'toggle':{
      if(v==='daemon'){
        S.connection.daemon=!S.connection.daemon;renderLayer(false);
      }else if(v==='sharing'||v==='hosting'){
        const key=v==='sharing'?'share':'daemon';
        const m=toolMachine();m[key]=!m[key];showSidebar();renderLayer(false);
      }else{
        P[v]=!P[v];changePrefs();
      }
      break;
    }
    case 'forward':{const m=toolMachine();m.forward=!m.forward;showSidebar();renderLayer(false);break}
    case 'connection-tab':S.connection.tab=v;renderLayer(false);break;
    case 'pick-host':{
      const list=S.connection.imports;
      S.connection.imports=list.includes(v)?list.filter(id=>id!==v):[...list,v];renderLayer(false);break;
    }
    case 'import':addServers();break;
    case 'start-connection':startConnection();break;
    case 'inbox-search':S.searchFiles=!S.searchFiles;S.q='';renderLayer(false);$('#file-search')?.focus();break;
    case 'filter':S.filter=v;renderLayer(false);break;
    case 'clear-search':S.q='';renderLayer(false);$('#file-search')?.focus();break;
    case 'read-all':for(const f of S.files)if(f.progress>=100)f.read=true;showSidebar();renderLayer(false);break;
    case 'demo-send':tryDelivery();break;
    case 'pause':{
      const f=S.files.find(f=>f.id===v);f.paused=!f.paused;renderLayer(false);transfer();break;
    }
    case 'copy':copyText(v);break;
    case 'find':findText();break;
    case 'close-find':hideFind();focusShell();break;
    case 'next':case 'prev':stepMatch(a==='next'?1:-1);break;
    default:console.warn('Unknown action',a);
  }
}
let tipTimer;
function hideTip(){clearTimeout(tipTimer);$('#hint').hidden=true}
document.addEventListener('pointerover',event=>{
  if(event.pointerType!=='mouse')return;
  const node=event.target.closest('[data-tip]');
  hideTip();if(!node)return;
  tipTimer=setTimeout(()=>{
    if(!node.isConnected||!node.matches(':hover'))return;
    const hint=$('#hint'),r=node.getBoundingClientRect();
    hint.innerHTML=esc(node.dataset.tip)+(node.dataset.key?`<span>${esc(node.dataset.key)}</span>`:'');
    hint.hidden=false;
    hint.style.left=Math.max(6,Math.min(innerWidth-hint.offsetWidth-6,r.left+(r.width-hint.offsetWidth)/2))+'px';
    hint.style.top=(r.bottom+hint.offsetHeight+10>innerHeight?r.top-hint.offsetHeight-8:r.bottom+7)+'px';
  },490);
});
document.addEventListener('pointerout',e=>{if(e.target.closest('[data-tip]'))hideTip()});
document.addEventListener('scroll',hideTip,true);
document.addEventListener('pointerdown',e=>{
  hideTip();
  if(!e.target.closest('#menu,.hover-action,[data-do$="-menu"]'))hideMenu();
});
document.addEventListener('click',e=>{
  if(narrow()&&!S.collapsed&&e.target.closest('#desk,#workbench')&&!e.target.closest('#sidebar')){flipRail();return}
  if(e.target===$('#veil')){dismiss();return}
  const target=e.target.closest('[data-do]');
  if(target&&!target.disabled){
    if(target.closest('#notices'))clearNotice();
    perform(target.dataset.do,target.dataset.value,target);
  }
});
document.addEventListener('dblclick',e=>{
  if(e.target.id==='tabbar'||e.target.classList.contains('rail-head'))setFull();
});
document.addEventListener('input',e=>{
  switch(e.target.id) {
    case 'term-query':S.match=0;highlight();break;
    case 'file-search':S.q=e.target.value;$('.inbox-list').innerHTML=fileList();break;
    case 'ssh-address':S.connection.address=e.target.value;$('#form-error').textContent='';break;
    case 'launch-search':S.query=e.target.value;$('#quick-list').innerHTML=quickResults();break;
  }
});
document.addEventListener('change',e=>{
  if(!e.target.dataset.pref)return;
  P[e.target.dataset.pref]=e.target.value;changePrefs();
});
document.addEventListener('keydown',e=>{
  if(e.isComposing||e.defaultPrevented)return;
  const cmd=e.ctrlKey||e.metaKey,k=e.key.toLowerCase(),node=e.target;
  hideTip();
  if(k==='escape'){
    e.preventDefault();
    if(S.menu)hideMenu();
    else if(S.away)restore();
    else if(S.layer==='inbox'&&S.searchFiles)perform('inbox-search');
    else if(S.layer==='preview'||S.layer==='receive')openLayer('inbox');
    else if(S.layer)dismiss();
    else if(S.find)perform('close-find');
    else if(!S.collapsed&&narrow())flipRail();
    else if(S.full)setFull();
    else if(groupOf()?.zoom)onlyPane(current().id);
    else focusShell();
    return;
  }
  if(S.away)return;
  if(S.layer){
    if(S.layer==='compose'&&/^[1-9]$/.test(k)&&S.pick.options[k-1]){e.preventDefault();updatePicker(S.pick.options[k-1].id);return}
    if(S.layer==='compose'&&k==='enter'&&(cmd||!node.matches('button'))){e.preventDefault();applySplit();return}
    if(S.layer==='switch'&&['arrowdown','arrowup','enter'].includes(k)&&node.id==='launch-search'){
      e.preventDefault();
      const list=$$('.result'),next=list.findIndex(el=>el.classList.contains('selected'))+(k==='arrowdown'?1:k==='arrowup'?-1:0);
      if(!list.length)return;
      const item=list[(next+list.length)%list.length];
      if(k==='enter'){item.click();return}
      list.forEach(x=>x.classList.toggle('selected',x===item));item.scrollIntoView({block:'nearest'});
    }else if(k==='enter'&&node.id==='ssh-address'){e.preventDefault();startConnection()}
    else if(k==='enter'&&node.id==='page-name'){e.preventDefault();perform('save-page')}
    else if(k==='enter'&&node.id==='file-search'){e.preventDefault();$('.inbox-list button.file')?.click()}
    else if(k==='f'&&cmd&&S.layer==='inbox'){e.preventDefault();findText()}
    else if(k==='tab'&&!e.ctrlKey){
      const focusable=$$('button:not(:disabled),input,select,[tabindex="0"]',$('#layer')).filter(el=>el.getClientRects().length);
      const first=focusable[0],last=focusable.at(-1);
      if(e.shiftKey&&(node===first||!focusable.includes(node))){e.preventDefault();last?.focus()}
      else if(!e.shiftKey&&(node===last||!focusable.includes(node))){e.preventDefault();first?.focus()}
    }
    return;
  }
  if(S.find&&k==='enter'&&node.id==='term-query'){e.preventDefault();stepMatch(e.shiftKey?-1:1);return}
  if(!cmd&&k==='?'&&!node.matches('input,textarea,select')){e.preventDefault();openLayer('about');return}
  if(!cmd)return;
  const id=({k:'switch',b:'rail',d:'split',t:'new-tab',',':'settings',f:'find',w:'close-tab',i:e.shiftKey?'inbox':null})[k];
  if(id){e.preventDefault();perform(id,id==='close-tab'?current().id:'');return}
  if(/^[1-9]$/.test(k)&&units()[k-1]){e.preventDefault();chooseTab(units()[k-1].id)}
});
let compact=narrow();
window.addEventListener('resize',()=>{
  hideMenu();hideTip();
  if(compact!==narrow()){
    compact=narrow();S.collapsed=compact;refresh();
  }
  moveIndicator();dimensions();
});
new ResizeObserver(()=>{
  dimensions();
}).observe($('#panes'));
refresh();focusShell();
document.fonts.ready.then(()=>{moveIndicator();dimensions()});
