// File receipts, connection steps and persisted preferences are represented in memory only.
function demoFiles(){
  return [
    {id:'f1',name:'run-07.md',source:'orion',size:'12 KB',time:'10:32',progress:100,read:false},
    {id:'f2',name:'loss-curve.png',source:'orion',size:'328 KB',time:'10:31',progress:100,read:false},
    {id:'f3',name:'metrics.csv',source:'orion',size:'64 KB',time:'09:48',progress:100,read:true},
    {id:'f4',name:'adapter-v2.zip',source:'studio',size:'186 MB',time:'22:10',progress:100,read:true,old:true},
    {id:'f5',name:'inference.py',source:'studio',size:'6 KB',time:'17:05',progress:100,read:true,old:true}
  ];
}
let connectTimer,noticeTimer,transferTimer;
const action=(id,label,val='',className='',icon='')=>`<button class="btn ${className}" ${act(id,val)}>${icon?ico(icon,15):''}${label}</button>`;
const check=(id,state,label)=>`<button role="switch" aria-label="${esc(label)}" aria-checked="${state}" class="switch ${state?'enabled':''}" ${act('toggle',id)}><i></i></button>`;
const label=(name,hint='')=>`<div class="grow"><div class="label">${name}</div>${hint?`<p class="subtle">${hint}</p>`:''}</div>`;

function segments(doName,list,active){
  return `<div class="pill-tabs">${list.map(([id,text,i])=>`<button class="${active===id?'chosen':''}" ${act(doName,id)} aria-pressed="${active===id}">${i?ico(i,15):''}${text}</button>`).join('')}</div>`;
}
function heading(title,icon,back='',extra=''){
  return `<div class="heading">${back?iconBtn('back','arrow-left',L('返回','Back'),back,'',18,'back'):ico(icon,19)}<h2 class="ellipsis" id="dialog-title">${title}</h2>${extra}${iconBtn('dismiss','x',L('关闭','Close'),'','Esc',18)}</div>`;
}
function cancelSave(actionName,saveText,left='',disabled=false){
  return `<div class="foot">${left}<span class="grow"></span>${action('dismiss',L('取消','Cancel'))}<button class="btn primary" ${act(actionName)} ${disabled?'disabled':''}>${saveText}</button></div>`;
}
function select(name,key,values){
  return `<div class="select"><select data-pref="${key}" aria-label="${name}">${values.map(([id,text])=>`<option value="${id}" ${P[key]===id?'selected':''}>${text}</option>`).join('')}</select>${ico('chevrons-up-down',14)}</div>`;
}
function setting(text,control,hint='',cls=''){return `<div class="setting ${cls}">${label(text,hint)}${control}</div>`}
function appearance(){
  const style=[
    ['night',L('夜幕','Dusk'),'#14151f','#242538','#2b2d40','#dcddec','#b6a3ff'],
    ['mist',L('晨雾','Mist'),'#fff','#e3e5ee','#edeef4','#54627a','#746ac2'],
    ['pine',L('松林','Pine'),'#101b19','#1e3230','#233838','#ccede1','#8ccbae']
  ];
  const lang=L('语言','Language'),fonts=L('终端字体','Terminal font'),ui=L('界面字体','Interface font'),system=L('跟随系统外观','Follow system appearance');
  const accents=[L('鸢尾紫','Iris'),L('湖蓝','Blue'),L('薄荷','Mint'),L('蜂蜜','Honey'),L('珊瑚','Coral'),L('樱粉','Pink')];
  const col=root.dataset.theme==='mist'?1:0;
  return `<div class="setting">${label(L('主题','Theme'))}<span class="subtle">${system}</span>${check('system',P.system,system)}</div>
    <div class="style-choices">${style.map(([id,name,d,r,h,t,a])=>`<button ${act('theme',id)} aria-pressed="${root.dataset.theme===id}" class="${root.dataset.theme===id?'chosen':''}">
      <span class="swatch-window" style="--demo:${d};--demo-rail:${r};--demo-head:${h};--demo-ink:${t};--demo-accent:${a}"><span class="left"><b></b><b></b><b></b></span><span class="top"></span><span class="sample-lines"><b></b><b></b><b></b><b></b></span></span>${name}</button>`).join('')}</div>
    ${setting(L('主题色','Accent color'),`<div class="swatches">${palette.map((colors,i)=>`<button ${act('accent',i)} ${tip(accents[i])} aria-pressed="${i===P.color}" class="${i===P.color?'chosen':''}" style="--pick:${colors[col]}">${i===P.color?ico('check',14):''}</button>`).join('')}</div>`)}
    ${setting(fonts, select(fonts,'font',[['nerd','JetBrains Mono Nerd'],['system',L('系统等宽字体','System monospace')]])+
      `<div class="quantity"><button class="icon" ${act('fontsize',-1)} ${tip(L('缩小字号','Smaller type'))} ${P.size<=10?'disabled':''}>${ico('minus',14)}</button><output>${P.size}</output><button class="icon" ${act('fontsize',1)} ${tip(L('增大字号','Larger type'))} ${P.size>=24?'disabled':''}>${ico('plus',14)}</button></div>`,'','font-set')}
    <div class="type-preview"><span class="sky"><span class="nf">&#xe5ff;</span> ~/aurora</span>  <span class="purple"><span class="nf">&#xe725;</span> main</span><br><span class="aqua">❯</span> AaBb 0O1l → ${L('构建完成','Build complete')} <span class="sample-caret"></span></div>
    ${setting(ui,select(ui,'ui',[['manrope','Manrope'],['system',L('系统字体','System font')]]))}
    ${setting(lang,select(lang,'lang',[['zh','简体中文'],['en','English']]))}`;
}
function behavior(){
  return [
    ['session',L('保留终端会话','Keep sessions'),L('关闭窗口后保留本机进程，重开时接着工作。','Keep local processes alive when you close the window.')],
    ['receive',L('自动收件','Receive automatically'),L('将已连接服务器发来的文件保存到收件箱。','Save files from connected servers to Inbox.')],
    ['paste',L('多行粘贴前确认','Confirm multiline paste'),L('执行多行命令前先看一遍内容。','Review multiline commands before sending them.')],
    ['clipboard',L('允许终端写入剪贴板','Allow clipboard writes'),L('用于远程编辑器通过 OSC 52 复制文本。','Let remote editors copy text through OSC 52.')],
    ['reduced',L('减少动态效果','Reduce motion'),L('关闭弹簧过渡与短暂的焦点高亮。','Skip spring transitions and focus highlights.')],
    ['tray',L('显示状态栏图标','Menu bar icon'),L('在下方导览区点终端图标，试用状态栏菜单。','Use the terminal icon in the guide below to preview this menu.')]
  ].map(([k,title,note])=>setting(title,check(k,P[k],title),note)).join('')+
    `<div class="notice-box">${ico('info',16)}${L('这是交互稿。会话、文件与权限操作都使用本页示例。','Session, file and permission actions use local demo data.')}</div>`;
}
function keysView(){
  return [
    [L('快速切换','Quick switch'),'⌘ K'],[L('新建终端','New terminal'),'⌘ T'],[L('关闭标签','Close tab'),'⌘ W'],
    [L('收起或展开侧栏','Toggle sidebar'),'⌘ B'],[L('组合分屏','Create split'),'⌘ D'],
    [L('在终端中查找','Find in terminal'),'⌘ F'],[L('打开收件箱','Show Inbox'),'⇧ ⌘ I'],
    [L('清屏','Clear screen'),'Ctrl L'],[L('打开设置','Open settings'),'⌘ ,'],[L('返回终端','Return to terminal'),'Esc']
  ].map(([name,keys])=>`<div class="shortcut">${name}<span>${keys.split(' ').map(k=>`<kbd>${k}</kbd>`).join('')}</span></div>`).join('')+
    `<p class="subtle" style="margin-top:13px">${L('浏览器可能保留部分组合键，网页里也可直接点击相应控件。','Browsers reserve some shortcuts. You can also click their controls.')}</p>`;
}
function servers(){
  return `<div class="hosts-head">
    ${action('connect',L('添加服务器','Add server'),'quick','primary')}
    ${action('connect',L('导入服务器','Import servers'),'import')}
  </div>
  <p class="subtle">${L('导入后保存在未连接列表中，首次打开工作页时才连接。','Imported servers stay disconnected until you open a workspace.')}</p>
  <div class="hosts-list">${S.machines.map(m=>`<button class="result" ${act('manage-server',m.id)}>
    ${ico(m.local?'laptop':'server',17)}
    <span class="grow ellipsis">${esc(m.name)}</span>
    ${!m.local&&m.live?'<span class="dot"></span>':''}
    <span class="subtle">${m.live?L('连接与端口','Connection tools'):L('连接','Connect')}</span>${ico('chevron-right',14)}
  </button>`).join('')}</div>`;
}
function preferences(){
  return heading(L('设置','Settings'),'settings')+segments('prefs-tab',[
    ['appearance',L('外观','Appearance'),'palette'],['behavior',L('行为','Behavior'),'sliders-horizontal'],['servers',L('服务器','Servers'),'server'],['keys',L('快捷键','Shortcuts'),'keyboard']
  ],S.prefTab)+`<div class="content" id="pref-body">${S.prefTab==='appearance'?appearance():S.prefTab==='behavior'?behavior():S.prefTab==='servers'?servers():keysView()}</div>`+
    cancelSave('save-settings',L('完成','Done'),S.prefTab==='appearance'?action('default-appearance',L('恢复默认外观','Reset appearance'),'','link first'):'');
}
function changePrefs(){
  const scroll=$('#pref-body')?.scrollTop;
  const from=document.activeElement;
  const key=from?.dataset?.pref;
  const selector=key?`[data-pref="${key}"]`:from?.dataset?.do?`[data-do="${from.dataset.do}"][data-value="${from.dataset.value}"]`:null;
  refresh();guide(true);renderLayer(false);
  if(scroll)$('#pref-body').scrollTop=scroll;
  if(selector)$(selector,$('#layer'))?.focus({preventScroll:true});
}
function quickResults(){
  const list=S.machines.flatMap(m=>m.pages.map(p=>({id:p.id,kind:'page',icon:'folder',title:p.name,description:m.name,alias:m.user+'@'+m.host})));
  for(const [id,i,t,hint] of [
    ['new-tab','plus',L('新建终端','New terminal'),'⌘ T'],['split','columns-2',L('组合分屏','Create split'),'⌘ D'],['inbox','inbox',L('收件箱','Inbox'),'⇧ ⌘ I'],['connect','server',L('添加服务器','Add server'),'SSH'],['settings','settings',L('设置','Settings'),'⌘ ,'],['tools','panel-right',L('连接与端口','Connection tools'),'']
  ])list.push({id,kind:'action',icon:i,title:t,description:hint});
  const terms=S.query.toLocaleLowerCase().trim().split(/\s+/);
  const results=list.filter(r=>{
    const text=[r.title,r.description,r.alias,r.id].join(' ').toLocaleLowerCase();
    return terms.every(term=>text.includes(term));
  });
  return results.map((r,i)=>`${i===0||r.kind!==results[i-1].kind?`<div class="group-title">${r.kind==='page'?L('工作页','Workspaces'):L('操作','Actions')}</div>`:''}<button class="result ${i===0?'selected':''}" ${act('jump',r.id)}>${ico(r.icon,16)}<span class="grow">${esc(r.title)}</span><span class="subtle">${esc(r.description)}</span></button>`).join('')||`<div class="empty">${L('找不到匹配项','No results')}</div>`;
}
function launcher(){
  const title=L('切换工作页或查找操作','Find a workspace or action');
  return `<div class="field">${ico('search',19)}<input id="launch-search" placeholder="${title}" aria-label="${title}" autocomplete="off" autocapitalize="none">${action('dismiss','Esc','','link')}</div><div class="content" id="quick-list">${quickResults()}</div><div class="foot"><span>↑ ↓  ${L('选择','Select')}</span><span>↵  ${L('打开','Open')}</span></div>`;
}
function aboutView(){
  const notes=[
    ['panel-left',L('先看到正在工作的地方','The workspace comes first'),L('左边选设备和工作页，顶部只切换当前页的终端。关闭键留在标签左侧。点绿色窗口按钮，可以隐藏网页导览。','Pick a machine and workspace on the left. Tabs belong to that workspace. Click the green window control to hide the guide.')],
    ['columns-2',L('回到刚才的输入位置','Keep your place'),L('勾选标签组合分屏。分隔线可拖动，双击等分。收件箱与设置浮在原终端上，按 Esc 返回，没输完的命令还在。','Drag the split divider or double-click to balance. Press Esc to return from Inbox or Settings with your draft intact.')],
    ['send',L('从云端送回文件','Bring files back'),L('在 orion 里输入下面的命令，或点击下方按钮。收件时可以继续打字，完成后再看文件。','In orion run the command below or use the button. Continue typing while the file arrives.')]
  ];
  return heading(L('Retty 交互设计稿','Retty interactive study'),'info')+`<div class="content">
    <p class="body-note" style="padding-bottom:14px">${L('这是独立的网页演示。所有命令、服务器和文件都使用示例数据，刷新后重置。','A local prototype using sample commands, servers and files. Reload to reset.')}</p>
    ${notes.map(([icon,title,body])=>`<div class="guide-note flex">${ico(icon,19)}<div class="grow"><div class="label">${title}</div><p>${body}</p></div></div>`).join('')}
    <pre class="command-code" style="margin-top:0"><code class="grow">retty send outputs/evaluation.md</code>${iconBtn('copy','copy',L('复制命令','Copy command'),'retty send outputs/evaluation.md')}</pre>
  </div><div class="foot">${action('reset-demo',L('重置演示','Reset demo'),'','link first','rotate-ccw')}<span class="grow"></span>${action('demo-send',L('试收一个文件','Try a delivery'),'','primary','send')}</div>`;
}

const sampleHosts=[
  {id:'nova',name:'nova',user:'dev',host:'nova.example',port:22,platform:'Linux · x86_64'},
  {id:'build',name:'build-arm',user:'ci',host:'build.example',port:2222,platform:'Linux · ARM64'},
  {id:'nas',name:'archive',user:'dev',host:'nas.example',port:22,platform:'FreeBSD',basic:true}
];
function serverForm(){
  const quick=S.connection.tab==='quick',connected=S.machines.map(m=>m.host);
  const available=sampleHosts.filter(m=>!connected.includes(m.host));
  const chosen=available.filter(m=>S.connection.imports.includes(m.id));
  const host=L('保持会话并接收文件','Keep sessions & receive files');
  return heading(L('添加服务器','Add server'),'server')+
    segments('connection-tab',[['quick',L('快速连接','Quick connect'),'terminal'],['import',L('导入 SSH 配置','Import SSH config'),'folder-input']],S.connection.tab)+
    `<div class="content">
    ${quick?`<label class="label" for="ssh-address">${L('SSH 命令或地址','SSH command or address')}</label>
      <div class="field">${ico('terminal',17)}<input id="ssh-address" value="${esc(S.connection.address)}" spellcheck="false" autocapitalize="off" autocomplete="off" placeholder="ssh dev@nova.example"></div>
      <div class="subtle">${L('仅模拟连接，无需密码。可以直接试用示例地址。','Demo only. Use the example address without a password.')}</div>
      <div id="form-error" role="alert" class="error-text"></div>`:
      `<p class="subtle" style="margin-bottom:12px">${L('来自 ~/.ssh/config 的示例。导入只保存主机，首次打开时才连接。','Sample ~/.ssh/config. Imported hosts connect when you open a workspace.')}</p>
      ${available.map(m=>`<button class="import-row ${chosen.includes(m)?'selected':''}" aria-pressed="${chosen.includes(m)}" ${act('pick-host',m.id)}><span class="box">${chosen.includes(m)?ico('check',13):''}</span>
        <span class="grow"><span class="label">${m.name}</span><span class="subtle">${m.user}@${m.host}${m.port===22?'':':'+m.port}</span></span><span class="subtle">${m.platform}</span></button>`).join('')||`<p class="empty">${L('示例服务器均已导入','All sample hosts imported')}</p>`}`}
      ${setting(host,check('daemon',S.connection.daemon,host),S.connection.daemon?
      L('首次连接时自动检查兼容性并部署 Retty 服务。不兼容时仍可用普通 SSH。','Retty checks compatibility and installs the service on first use. Other hosts can use plain SSH.'):
      L('使用普通 SSH，关闭窗口后会话将结束。','Plain SSH sessions end when the window closes.'))}
    </div>`+cancelSave(quick?'start-connection':'import',quick?L('连接','Connect'):L('导入 '+chosen.length+' 台','Import '+chosen.length),'',!quick&&!chosen.length);
}
function parseHost(text){
  let line=text.trim().replace(/^ssh\s+/,'').replace(/^ssh:\/\//,'');
  const port=line.match(/(?:^|\s)-p\s*(\d+)(?:\s|$)/);
  if(port)line=line.replace(port[0],' ').trim();
  const parts=line.match(/^(?:([a-zA-Z_][\w.-]*)@)?([\w-]+(?:\.[\w-]+)*)(?::(\d+))?$/);
  if(!parts||port&&parts[3])return null;
  const n=Number(parts[3]||port?.[1]||22);
  if(!n||n>65535)return null;
  const [,user,host]=parts;
  const known=sampleHosts.find(h=>[h.name,h.host].includes(host));
  return {name:known?.name||host,host:known?.host||host,user:user||known?.user||'hw',platform:known?.platform||'Linux · x86_64',basic:!!known?.basic,port:n};
}
function toMachine(host){
  return {...host,id:'m'+nextId++,pages:[folder('Home','~')],latency:31,live:false,open:false,daemon:S.connection.daemon&&!host.basic};
}
function addServers(){
  const chosen=sampleHosts.filter(a=>S.connection.imports.includes(a.id)&&!S.machines.some(m=>m.host===a.host));
  const pending=chosen.map(toMachine);
  if(!pending.length)return;
  S.machines.push(...pending);
  S.inactive=true;
  dismiss();
  S.collapsed=false;refresh();
  $('#locations').scrollTop=$('#locations').scrollHeight;
  notice(L('已导入 '+pending.length+' 台服务器','Imported '+pending.length+' hosts'),'page',L('打开 ','Open ')+pending[0].name,'server',4800,pending[0].pages[0].id);
}
function startConnection(){
  const host=parseHost($('#ssh-address').value);
  if(!host){
    $('#form-error').textContent=L('请输入有效地址，例如 ssh dev@nova.example -p 22。','Enter an address like ssh dev@nova.example -p 22.');
    $('#ssh-address').focus();return;
  }
  const existing=S.machines.find(m=>m.host===host.host&&m.user===host.user&&(m.port||22)===host.port);
  if(existing?.live){closeLayer();selectPage(existing.pages[0].id);return}
  const m=existing||toMachine(host);
  beginConnection(m,!existing,m.pages[0].id);
}
function beginConnection(m,create,id){
  if(S.layer)closeLayer(false);
  S.pending={m,create,id,stage:0};
  S.progress=[
    L('正在建立 SSH 连接','Opening SSH connection'),
    L('检查系统与架构','Checking system compatibility'),
    m.daemon?L('部署 Retty 服务','Installing the Retty service'):L('打开普通 SSH 会话','Opening a plain SSH session')
  ];
  openLayer('progress');
  function next(){
    if(S.layer!=='progress')return;
    if(++S.pending.stage<3){renderLayer(false);connectTimer=setTimeout(next,580);return}
    if(create)S.machines.push(m);
    m.live=true;m.open=true;
    const t=m.pages[0].tabs[0];
    if(t.entries.length===0)t.entries.push({cmd:'pwd',cwd:'~'});
    closeLayer(false);selectPage(id);$('#locations .selected')?.scrollIntoView({block:'nearest'});
    notice(m.basic?L('当前系统仅支持普通 SSH，已直接连接','Connected using plain SSH on this platform'):L('已连接 ','Connected to ')+m.name,'tools',L('详情','Details'),'check');
  }
  connectTimer=setTimeout(next,540);
}
function connectionProgress(){
  const {m,stage}=S.pending;
  return heading(L('连接服务器','Connect to server'),'server')+`<div class="content">
    <div class="setup-stage"><div class="host-icon">${ico('server',21)}</div><div class="grow"><b>${esc(m.user)}@${esc(m.name)}</b><p class="subtle">${S.progress[stage]}</p></div></div>
    <div class="progress-track"><i style="width:${[24,60,91][stage]}%"></i></div>
    <p class="subtle" style="margin-top:12px">${stage?esc(m.platform||'Linux · x86_64'):L('模拟连接','Simulated connection')}</p>
  </div><div class="foot end">${action('dismiss',L('取消','Cancel'))}</div>`;
}
function toolMachine(){return S.machines.find(m=>m.id===S.toolsMachine)||machine()}
function toolPanel(){
  const m=toolMachine(),daemon=L('保持会话并接收文件','Keep sessions & receive files');
  const sharing=L('共享本机网络','Share local network');
  const details=[[L('连接方式','Connection'),m.local?L('本机','Local'):m.daemon?'SSH + Retty':'SSH'],[L('系统','System'),m.local?'macOS · arm64':m.platform||'Linux · x86_64'],[L('工作目录','Directory'),m===machine()?current().cwd:m.pages[0].dir]];
  return heading(L('连接与端口','Connection tools'),'panel-right')+`<div class="content grow">
    <div class="host-detail" style="margin-top:0"><div class="line"><span class="dot"></span><span class="ellipsis">${esc(m.name)}</span></div>
      ${details.map(([key,value])=>`<div class="meta-line"><span>${key}</span><span>${esc(value)}</span></div>`).join('')}
    </div>
    ${m.local?'':m.basic?`<div class="notice-box">${ico('info',16)}${L('该设备支持普通 SSH，暂不支持会话托管。','Session hosting is unavailable. Plain SSH is supported.')}</div>`:setting(daemon,check('hosting',m.daemon,daemon),L('通过服务器上的 Retty 服务托管终端。','Use the Retty service on this server.'))}
    ${m.local?'':setting(sharing,check('sharing',!!m.share,sharing),m.share?'socks5h://127.0.0.1:23670':L('对这台服务器的新终端生效。','Applies to new sessions on this host.'))}
    <div class="group-title" style="margin:22px 0 2px">${L('端口转发','Port forwarding')}</div>
    ${m.local?`<p class="subtle">${L('本机终端可以直接访问本地端口。','Local terminals can access ports directly.')}</p>`:
    `<div class="port"><div class="grow"><code>localhost:6006</code><p class="subtle">${m.forward?L('已转发至本机 6006','Forwarding to local port 6006'):L('TensorBoard 服务','TensorBoard service')}</p></div>${action('forward',m.forward?L('停止','Stop'):L('转发','Forward'),'',m.forward?'':'accent')}</div>`}
    <div class="notice-box">${ico('info',16)}${L('这里使用演示连接，所有操作只在当前网页生效。','This demo connection only changes the current web page.')}</div>
  </div>`;
}

function fileInfo(f){
  const suffix=f.name.split('.').at(-1).toLowerCase();
  const [symbol,shade]=({md:['file-text','sky'],png:['file-image','purple'],csv:['file-spreadsheet','leaf'],zip:['file-archive','amber'],py:['file-code','aqua']})[suffix]||['file','muted'];
  return `<span class="doc" style="--doc:var(--${shade})">${ico(symbol,31)}</span>`;
}
function fileName(f){
  return `<span class="line"><span class="file-name ellipsis">${esc(f.name)}</span>${!f.read&&f.progress>=100?'<span class="dot"></span>':''}</span>`;
}
function fileList(){
  const group=S.files.filter(f=>(S.filter==='all'||(S.filter==='new'&&!f.read&&f.progress===100)||(S.filter==='active'&&f.progress<100))
    &&(f.name+' '+f.source).toLowerCase().includes(S.q.trim().toLowerCase()));
  if(!group.length)return `<div class="empty">${ico(S.q?'search':'inbox',28)}${S.q?L('没有找到匹配文件','No files found'):S.filter==='new'?L('文件都已读完','All caught up'):L('目前没有传输任务','No transfers in progress')}<br>${S.q?action('clear-search',L('清空搜索','Clear search'),'','link'):action('receive',L('如何从服务器发送','How to send files'),'','link')}</div>`;
  return group.map((f,i)=>{
    const active=f.progress<100,meta=esc(f.source)+' · '+f.size;
    const title=!i||!!f.old!==!!group[i-1].old?`<div class="group-title">${f.old?L('昨天','Yesterday'):L('今天','Today')}</div>`:'';
    return title+(active?
      `<div class="file"><span>${fileInfo(f)}</span><span class="file-info">${fileName(f)}<span class="subtle">${esc(f.source)} · ${f.paused?L('已暂停','Paused'):L('接收中','Receiving')} <span id="percent-${f.id}">${f.progress}%</span></span><span class="progress-track"><i id="track-${f.id}" style="width:${f.progress}%"></i></span></span>${iconBtn('pause',f.paused?'play':'pause',f.paused?L('继续接收','Resume'):L('暂停','Pause'),f.id)}</div>`:
      `<div class="receipt"><button class="file" ${act('preview',f.id)}>${fileInfo(f)}<span class="file-info">${fileName(f)}<span class="subtle ellipsis">${meta}</span></span><span class="when">${f.time}</span></button>
        <div class="receipt-actions">${iconBtn('reveal-file','folder-open',L('在 Finder 中显示','Show in Finder'),f.id)}
        ${iconBtn('file-menu','ellipsis',L('文件操作','File actions'),f.id)}</div></div>`);
  }).join('');
}
function inbox(){
  const find=L('搜索文件名或来源','Search by name or source');
  return heading(L('收件箱','Inbox'),'inbox','',iconBtn('inbox-search','search',find,'','⌘F',17,S.searchFiles?'on':''))+
    `<div class="inbox-filters">${S.searchFiles?`<div class="field">${ico('search',16)}<input id="file-search" value="${esc(S.q)}" placeholder="${find}" aria-label="${find}" autocomplete="off">${iconBtn('clear-search','x',L('清除','Clear'),'','',14)}</div>`:''}
    ${segments('filter',[
      ['all',L('全部','All')],['new',L('未读','Unread')+` <small>${unread()}</small>`],['active',L('传输中','Transfers')+` <small>${S.files.filter(f=>f.progress<100).length}</small>`]
    ],S.filter)}</div>
    <div class="content grow inbox-list">${fileList()}</div>
    <div class="foot logfoot">${action('receive',L('从服务器发送','Send from server'),'','link','terminal')}<span class="grow"></span>${unread()?action('read-all',L('全部标为已读','Mark all read'),'','accent','check-check'):action('demo-send',L('试收文件','Try a delivery'),'','accent','send')}</div>`;
}
function graph(){
  return `<div class="chart"><div class="spread"><b>Training loss</b><span>0.482</span></div>
    <svg viewBox="0 0 316 144" aria-label="Loss 2.104 → 0.482"><path stroke="var(--stroke)" stroke-dasharray="2 3" d="M0 20H316M0 50H316M0 80H316M0 110H316"/>
      <path fill="var(--tint)" d="M3 14L19 24 26 20 36 37 50 45 68 43 89 58 101 75 110 69 125 82 142 77 160 90 172 87 195 94 215 98 237 94 245 102 267 106 280 103 313 110V121H3Z"/>
      <path fill="none" stroke="var(--accent)" stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d="M3 14L19 24 26 20 36 37 50 45 68 43 89 58 101 75 110 69 125 82 142 77 160 90 172 87 195 94 215 98 237 94 245 102 267 106 280 103 313 110"/>
      <circle cx="313" cy="110" r="3" fill="var(--accent)"/>
      <g fill="currentColor" font-size="11"><text x="1" y="140">1</text><text x="149" y="140">4</text><text x="264" y="140">Epoch 8</text></g>
    </svg></div>`;
}
function filePreview(){
  const f=S.files.find(o=>o.id===S.file),ext=f.name.split('.').at(-1).toLowerCase();
  const table=`<table><thead><tr><th>Epoch</th><th>Loss</th><th>Accuracy</th></tr></thead><tbody>${[2.104,1.421,1.054,.835,.761,.604,.542,.482].map((loss,i)=>`<tr><td>${i+1}</td><td>${loss.toFixed(3)}</td><td>${[56.8,72.6,78.4,84.3,87.7,89.6,91.2,92.8][i]}%</td></tr>`).join('')}</tbody></table>`;
  const report=`<h3>Aurora · ${L('评估报告','Evaluation')}</h3><p>${L('完成 8 轮训练，验证集准确率达到 92.8%。最后一轮的模型已保存至','Training finished after eight epochs with 92.8% validation accuracy. The final checkpoint is in')} <code>outputs/weights.pt</code>。</p>${graph()}${table}`;
  const view=({md:report,png:graph(),csv:table,py:'<pre>from pathlib import Path\n\nmodel = Path("outputs/weights.pt")\nprint(model.name)</pre>'})[ext]||`<div class="empty">${ico('box',28)}${L('此文件类型暂不支持预览','No preview for this file type')}</div>`;
  return heading(L('文件预览','File preview'),'file','inbox')+`<div class="content grow"><div class="file-meta line">${fileInfo(f)}<div class="grow"><div class="file-name">${esc(f.name)}</div><p class="subtle">${esc(f.source)} · ${f.size} · ${f.time}</p></div></div>
    <article class="preview">${view}</article></div>
    <div class="foot file-actions">
      ${iconBtn('file-menu','ellipsis',L('文件操作','File actions'),f.id)}
      ${action('reveal-file',L('在 Finder 中显示','Show in Finder'),f.id,'link')}
      <span class="grow"></span>
      ${action('application-menu',L('打开方式…','Open with…'),f.id,'link')}
      ${action('open-file',L('打开','Open'),f.id,'primary')}
    </div>`;
}
function receiving(){
  return heading(L('从服务器发送','Send from server'),'send','inbox')+`<div class="content grow">
    <div class="guide-note flex">${ico('terminal',18)}<div class="grow"><div class="label">${L('在远程终端执行','In the remote shell')}</div>
    <p>${L('把文件路径交给 retty send，也可以让 Agent 帮你执行这条命令。','Provide a file path to retty send or have your agent run this command.')}</p>
    <div class="command-code"><code class="grow">retty send outputs/evaluation.md</code>${iconBtn('copy','copy',L('复制命令','Copy command'),'retty send outputs/evaluation.md')}</div></div></div>
    <div class="guide-note flex">${ico('inbox',18)}<div class="grow"><div class="label">${L('回来时，文件就在收件箱','Find the file in Inbox')}</div><p>${L('收件时可以继续工作，完成后再点开预览。服务器上的原文件保持不变。','Keep working, then open the preview. The source file stays on the server.')}</p></div></div>
    <div class="notice-box">${ico('info',16)}${L('网页只模拟收发示例报告。','The web demo simulates delivery of a sample report.')}</div>
    </div><div class="foot">${action('demo-send',L('试收一个文件','Try a delivery'),'','primary grow','send')}</div>`;
}
function receiveDemo(name){
  const date=new Date();
  const f={id:'f'+nextId+++'n',name,progress:0,paused:!P.receive,source:machine().name,size:'12 KB',time:date.toTimeString().slice(0,5),read:false};
  S.files.unshift(f);
  notice(P.receive?L('正在接收 ','Receiving ')+name:L('文件等待接收','File waiting in Inbox'),'inbox',L('查看','View'),'download',3500);
  transfer();
}
function stopTransfer(){clearInterval(transferTimer);transferTimer=null}
function transfer(){
  if(transferTimer)return;
  transferTimer=setInterval(()=>{
    const tasks=S.files.filter(f=>!f.paused&&f.progress<100);
    if(!tasks.length){stopTransfer();return}
    for(const f of tasks){
      f.progress=Math.min(100,f.progress+4);
      const track=$('#track-'+f.id);
      if(track){track.style.width=f.progress+'%';$('#percent-'+f.id).textContent=f.progress+'%'}
      if(f.progress===100){
        showSidebar();
        if(S.layer==='inbox'){
          const active=document.activeElement?.id==='file-search',offset=$('.inbox-list')?.scrollTop;
          if(S.filter==='active'&&!S.files.some(e=>e.progress<100))S.filter='all';
          renderLayer(false);if(offset)$('.inbox-list').scrollTop=offset;
          if(active)$('#file-search')?.focus();
        }
        if(!S.layer||S.layer==='inbox')notice(L('已收到 ','Received ')+f.name,'preview',L('预览','Preview'),'inbox',4200,f.id);
      }
    }
  },250);
}
function tryDelivery(){
  closeLayer(false);
  const m=S.machines.find(m=>m.id==='orion');
  m.live=true;m.daemon=true;
  selectPage(m.pages[0].id);
  const draft=current().input;
  runLine(current(),'retty send outputs/evaluation.md');
  current().input=draft;showPanes();
  openLayer('inbox');
}

function nameDialog(){
  const editing=!!S.renameId;
  const title=editing?L('重命名工作页','Rename workspace'):L('新建工作页','New workspace');
  const val=editing?machine(S.renameId).pages.find(p=>p.id===S.renameId).name:'';
  return heading(title,'folder')+`<div class="content"><div class="field">${ico('folder',17)}<input id="page-name" aria-label="${title}" placeholder="${L('工作页名称','Workspace name')}" maxlength="56" value="${esc(val)}" autocomplete="off"></div></div>`+cancelSave('save-page',editing?L('完成','Done'):L('创建','Create'));
}
function renderLayer(animate=true){
  const views={compose:picker,settings:preferences,inbox,preview:filePreview,receive:receiving,switch:launcher,connect:serverForm,tools:toolPanel,progress:connectionProgress,about:aboutView,rename:nameDialog};
  const drawer=['tools','inbox','preview','receive'].includes(S.layer);
  const kind=drawer?'drawer':({compose:'composer',switch:'launcher',settings:'prefs',connect:'add-server'})[S.layer]||'';
  $('#window').classList.toggle('drawer-open',drawer);
  $('#layer').innerHTML=`<section class="dialog ${kind}" role="dialog" ${S.layer==='switch'?'aria-label="'+L('快速切换','Quick switch')+'"':'aria-labelledby="dialog-title"'} tabindex="-1">${views[S.layer]()}</section>`;
  if(animate)motion($('.dialog'),drawer?{opacity:.32,transform:'translateX(62px)'}:{opacity:.18,transform:'translateY(10px) scale(.976)'},drawer?430:320);
}
function openLayer(id,value){
  hideMenu();hideFind();clearNotice();
  if(id==='tools')S.toolsMachine=value;
  if(id==='connect')S.fromServers=S.layer==='settings'&&S.prefTab==='servers';
  if(S.layer==='settings'&&id!=='settings'&&id!=='connect')closeLayer(false);
  if(S.layer==='progress'&&id!=='progress')clearTimeout(connectTimer);
  if(id==='settings'&&S.layer!=='settings'){S.before={...P};S.prefTab='appearance'}
  if(id==='connect'){S.connection={tab:value==='import'?'import':'quick',imports:['nova'],address:'ssh dev@nova.example',daemon:true}}
  if(id==='switch')S.query='';
  if(id==='inbox'&&!['preview','receive'].includes(S.layer)){S.filter='all';S.q='';S.searchFiles=false;S.fileScroll=0}
  if(id==='preview'){
    const f=S.files.find(f=>f.id===value);if(!f)return;
    S.fileScroll=$('.inbox-list')?.scrollTop||0;
    f.read=true;S.file=value;
  }
  if(narrow())S.collapsed=true;
  const wasOpen=!!S.layer;
  S.layer=id;
  $('#window').classList.add('modal-open');
  $('#workbench').classList.toggle('collapsed',S.collapsed);
  $('#workbench').inert=true;$('#lights').inert=true;
  showSidebar();showTabs();guide();renderLayer(!wasOpen);
  if(wasOpen)motion($('.dialog .content'),{transform:'translateX(9px)',opacity:.3},245);
  if(id==='inbox')$('.inbox-list').scrollTop=S.fileScroll||0;
  const focus=$('#launch-search')||$('#page-name')||$('.dialog');
  focus.focus({preventScroll:true});
  if(focus.id==='page-name')focus.select();
}
function dismiss(){
  if(S.layer==='connect'&&S.fromServers){
    S.layer='settings';S.fromServers=false;
    renderLayer(false);showSidebar();guide();$('.dialog').focus({preventScroll:true});
  }else closeLayer();
}
function closeLayer(focus=true,save=false){
  if(!S.layer)return;
  if(S.layer==='progress')clearTimeout(connectTimer);
  if((S.layer==='settings'||S.layer==='connect'&&S.fromServers)&&!save)P={...S.before};
  S.fromServers=false;
  S.layer=null;
  $('#layer').innerHTML='';
  $('#workbench').inert=false;$('#lights').inert=false;
  $('#window').classList.remove('modal-open','drawer-open');
  hideMenu();refresh();guide(true);
  if(focus)focusShell();
}
function clearNotice(){clearTimeout(noticeTimer);$('#notices').innerHTML=''}
function notice(text,id='',cta='',icon='check',duration=2800,value=''){
  clearNotice();
  $('#notices').innerHTML=`<div class="toast">${ico(icon,16)}<span>${esc(text)}</span>${id?`<button ${act(id,value)}>${esc(cta)}</button>`:''}</div>`;
  motion($('.toast'),{transform:'translateY(14px)',opacity:.2});
  noticeTimer=setTimeout(clearNotice,duration);
}
function hideMenu(){
  $('#menu').replaceChildren();$('[data-do].open')?.classList.remove('open');S.menu=null;
}
function menuFor(type,key,origin){
  const menuId=type+':'+key;
  if(S.menu===menuId){hideMenu();return}
  // Nested application choices replace the old popover at the same anchor.
  const a=origin.getBoundingClientRect();
  hideMenu();hideTip();S.menu=menuId;
  origin.classList.add('open');
  const list=[];
  let summary='';
  if(type==='tray-menu'){
    const live=S.machines.filter(m=>m.live);
    const n=live.reduce((n,m)=>n+m.pages.reduce((n,p)=>n+p.tabs.length,0),0);
    const online=live.filter(m=>!m.local).length;
    const channels=live.filter(m=>m.forward||m.share);
    summary=`<div class="menu-summary">${L('运行中的终端 '+n+' · 在线服务器 '+online,'Terminals '+n+' · Online servers '+online)}</div>`;
    list.push(['scene','square-terminal',L('显示 Retty','Show Retty'),'work'],
      ['inbox','inbox',L('收件箱','Inbox')+' · '+unread()],
      ...channels.map(m=>['tools','arrow-right-left',m.name+' · '+(Number(!!m.share)+Number(!!m.forward)),m.id]));
    if(!channels.length)list.push(['tools','arrow-right-left',L('网络通道  0','Network channels  0')]);
    list.push(['settings','settings',L('设置','Settings')],['minimize','circle-x',L('退出演示','Exit demo')]);
  }else if(type==='file-menu'){
    if(S.layer!=='preview')list.push(['open-file','external-link',L('打开','Open'),key],
      ['application-menu','app-window',L('打开方式…','Open with…'),key],
      ['reveal-file','folder-open',L('在 Finder 中显示','Show in Finder'),key]);
    list.push(['copy-file','copy',L('复制本机文件路径','Copy file path'),key],
      ['save-file','download',L('另存为…','Save as…'),key],
      ['remove-menu','x',L('删除本机副本','Delete local copy'),key]);
  }else if(type==='remove-menu'){
    const f=S.files.find(f=>f.id===key);
    summary=`<div class="menu-summary ellipsis">${esc(f.name)}</div>`;
    list.push(['remove-file','x',L('确认删除副本','Confirm removal'),key]);
  }else if(type==='application-menu'){
    const f=S.files.find(f=>f.id===key);
    summary=`<div class="menu-summary ellipsis">${esc(f.name)}</div>`;
    const apps=/\.png$/i.test(f.name)?[L('预览','Preview'),L('照片','Photos')]:/\.csv$/i.test(f.name)?['Numbers',L('文本编辑','TextEdit')]:[L('文本编辑','TextEdit'),L('代码编辑器','Code editor')];
    list.push(...apps.map(name=>['choose-app','app-window',name,key]));
  }else if(type==='machine-menu'){
    const m=S.machines.find(m=>m.id===key);
    list.push(['make-page','folder-plus',L('新建工作页','New workspace'),m.id],['page','terminal',L('打开终端','Open terminal'),m.pages[0].id]);
    if(m.live)list.push(['tools','settings-2',L('连接与端口','Connection tools'),m.id]);
  }else{
    list.push(['rename','pen-line',L('重命名','Rename'),key],['add-here','plus',L('新建终端','New terminal'),key]);
  }
  const menu=$('#menu'),box=$('#window').getBoundingClientRect();
  menu.innerHTML=`<div class="menu-pop ${type}">${summary}${list.map(([id,i,t,k])=>`<button class="menu-opt${id.startsWith('remove-')?' danger':''}" ${act(id,k)}>${ico(i,16)}<span class="ellipsis">${esc(t)}</span></button>`).join('')}</div>`;
  menu.style.left=Math.min(box.width-menu.clientWidth-9,Math.max(8,a.left-box.left-18))+'px';
  menu.style.top=Math.min(box.height-menu.clientHeight-9,a.bottom-box.top+4)+'px';
  motion($('.menu-pop'),{opacity:0,transform:'translateY(-4px) scale(.97)'},220);
}
function hideFind(){
  if(!S.find)return;
  clearHighlights();S.find=false;$('#find').innerHTML='';
}
function clearHighlights(){
  for(const m of $$('.screen mark[data-match]')){const p=m.parentNode;m.replaceWith(m.textContent);p.normalize()}
}
function findText(){
  if(S.layer==='inbox'){S.searchFiles=true;renderLayer(false);$('#file-search').focus();return}
  S.find=true;S.match=0;
  const title=L('查找终端内容','Find in terminal');
  $('#find').innerHTML=`<div class="finder"><input id="term-query" aria-label="${title}" placeholder="${title}" autocomplete="off"><span class="subtle" id="count"></span>${iconBtn('prev','chevron-up',L('上一个','Previous'),'','',15)}${iconBtn('next','chevron-down',L('下一个','Next'),'','',15)}${iconBtn('close-find','x',L('关闭查找','Close find'),'','Esc',15)}</div>`;
  $('#term-query').focus();motion($('.finder'),{opacity:.2,transform:'translateY(-6px)'},235);
}
function highlight(){
  clearHighlights();const query=$('#term-query')?.value.toLowerCase();
  if(!query){$('#count').textContent='';return}
  const walker=document.createTreeWalker($('#panes'),NodeFilter.SHOW_TEXT);
  const rows=[];let node;
  while((node=walker.nextNode())){
    if(!node.parentElement.closest('.screen .entry:not(.edit)')||node.parentElement.closest('svg'))continue;
    if(node.data.toLowerCase().includes(query))rows.push(node);
  }
  for(const row of rows){
    const frag=document.createDocumentFragment();
    let start=0;const txt=row.textContent,plain=txt.toLowerCase();
    for(let pos;(pos=plain.indexOf(query,start))!==-1;){
      const mark=document.createElement('mark');mark.dataset.match='';
      mark.textContent=txt.slice(pos,pos+query.length);
      frag.append(txt.slice(start,pos),mark);start=pos+query.length;
    }
    frag.append(txt.slice(start));row.replaceWith(frag);
  }
  stepMatch(0);
}
function stepMatch(delta){
  const all=$$('mark[data-match]');if(!all.length){$('#count').textContent='0 / 0';return}
  S.match=(S.match+delta+all.length)%all.length;
  all.forEach((m,i)=>m.classList.toggle('active',i===S.match));
  $('#count').textContent=`${S.match+1} / ${all.length}`;
  all[S.match].scrollIntoView({block:'nearest',inline:'nearest'});
}
async function copyText(text){
  try{
    if(!navigator.clipboard?.writeText)throw Error('clipboard unavailable');
    await navigator.clipboard.writeText(text);notice(L('已复制','Copied'));
  }catch{
    const el=document.createElement('textarea');
    el.value=text;el.readOnly=true;el.className='copy-fallback';el.style.cssText='position:fixed;top:0;left:0;width:1px;height:1px;opacity:0';
    document.body.append(el);el.select();const ok=document.execCommand('copy');el.remove();
    notice(ok?L('已复制','Copied'):L('请选中文字复制','Select the text to copy'));
  }
}
