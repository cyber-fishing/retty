// The prototype only interprets a few demo commands. No commands leave this page.
let nextId=1;
function shell(title, cwd, initial = [], kind='shell'){
  const tab={id:'t'+nextId++,title,cwd,kind,input:'',history:[],entries:[],line:-1,scroll:0};
  for (const cmd of initial) { tab.entries.push({cmd,cwd}); tab.history.push(cmd); }
  return tab;
}
function folder(name,dir,initial=[],extra=[]){
  const first=shell(dir.split('/').at(-1)==='~'?'zsh':dir.split('/').at(-1),dir,initial);
  return {id:'p'+nextId++,name,dir,tabs:[first,...extra],active:first.id,pair:[],ratio:.54};
}
function demoMachines(){
  const aurora=folder('Aurora','~/work/aurora',['fastfetch','ls'],[
    shell('nvtop','~/work/aurora',['nvtop'],'monitor'),
    shell('train.py','~/work/aurora',['python train.py --config configs/lora.yaml'],'train')
  ]);
  return [
    {id:'mac',name:'MacBook Pro',host:'macbook',user:'hw',local:true,live:true,open:true,
      pages:[folder('Home','~',['ls']),folder('Retty','~/work/retty',['git status','ls'])]},
    {id:'orion',name:'orion',host:'orion',user:'hw',live:true,open:true,latency:24,daemon:true,
      pages:[aurora,folder('Datasets','~/datasets',['ls'])]},
    {id:'studio',name:'studio',host:'studio',user:'hw',live:false,open:false,latency:38,daemon:true,
      pages:[folder('Playground','~/playground',['pwd'])]}
  ];
}
function workspace(){
  return S.machines.flatMap(m=>m.pages).find(p=>p.id===S.page);
}
function machine(id=S.page){
  return S.machines.find(m=>m.pages.some(p=>p.id===id));
}
function current(id=workspace().active){return workspace().tabs.find(t=>t.id===id)}
function isProject(cwd){return cwd==='~/work/aurora'||cwd==='~/work/retty'||cwd==='~/playground'}
function prompt(cwd,command,edit=false){
  const dir=`<span class="cwd"><span class="nf">&#xe5ff;</span>${esc(cwd)}</span>`;
  const branch=isProject(cwd)?'<span class="git"><span class="nf">&#xe725;</span>main</span>':'';
  const head=command.split(/\s/)[0];
  return `<div class="prompt">${dir}${branch}</div><div class="cmdline"><span class="arrow">❯</span>${edit
    ? `<div class="typed"><div class="mirror" aria-hidden="true"></div><input class="cmd" autocomplete="off" autocorrect="off" autocapitalize="none" spellcheck="false" aria-label="${L('模拟终端输入','Demo shell input')}" value="${esc(command)}"></div>`
    : `<span><span class="exe">${esc(head)}</span>${esc(command.slice(head.length))}</span>`}</div>`;
}
function fastfetch(){
  const m=machine();
  const specs=m.local
    ? [['OS','macOS 15.5 arm64'],['Host','MacBook Pro 14″'],['Shell','zsh 5.9'],['Terminal','Retty'],['CPU','Apple M4 Pro'],['Memory','12.4 GiB / 24 GiB']]
    : [['OS','Ubuntu 24.04.2 LTS'],['Kernel','6.8.0-52-generic'],['Shell','zsh 5.9'],['Terminal','Retty'],['GPU',m.id==='orion'?'NVIDIA A100 80GB':'NVIDIA RTX 4090'],['Memory','38.2 GiB / 125.6 GiB']];
  const chips=['#4b4c64','#f390a0','#95d6a4','#edd093','#85b9fa','#bca6ff','#88d6de','#e3e4ec'];
  return `<div class="fetch"><img class="fetch-art" draggable="false" alt="${L('山间落日的像素画','Pixel sunset over a mountain lake')}" src="${duskArt}">
    <div class="specs"><div class="user">${esc(m.user)}<span>@</span>${esc(m.host)}</div><div class="rule"></div>
      <dl>${specs.map(([k,v])=>`<dt>${k}</dt><dd title="${v}">${v}</dd>`).join('')}</dl>
      <div class="spectrum" aria-hidden="true">${chips.map(c=>`<b style="background:${c}"></b>`).join('')}</div>
    </div></div>`;
}
function items(cwd){
  const sets={
    '~':['Desktop/','Documents/','Downloads/','Library/','Movies/','Pictures/','Public/','work/'],
    '~/work':['aurora/','retty/','notebooks/','datasets/'],
    '~/work/retty':['assets/','daemon/','docs/','src/','Cargo.lock','Cargo.toml','LICENSE','README.md'],
    '~/work/aurora':['configs/','data/','outputs/','src/','README.md','eval.py','train.py','pyproject.toml'],
    '~/work/aurora/outputs':['evaluation.md','loss.csv','preview.png','weights.pt'],
    '~/work/aurora/configs':['base.yaml','lora.yaml','eval.yaml'],
    '~/work/aurora/src':['models/','utils/','loader.py','tokenizer.py'],
    '~/work/aurora/data':['raw/','processed/','manifest.json'],
    '~/datasets':['images/','labels/','samples/','splits/','catalog.csv','prepare.py','stats.json','README.md']
  };
  return sets[cwd]||['assets/','src/','README.md','main.py'];
}
function listing(cwd){
  return '<div class="files">'+items(cwd).map(name=>{
    const directory=name.endsWith('/');
    const [glyph,color]=directory?['f07b','sky']:name.endsWith('.py')?['e73c','amber']:name.endsWith('.md')?['f15c','aqua']:name.endsWith('toml')?['e615','rose']:['f15b','purple'];
    return `<span class="${directory?'folder':''}"><i style="font-style:normal" class="nf ${color}">&#x${glyph};</i>${esc(name.replace(/\/$/,''))}</span>`;
  }).join('')+'</div>';
}
function series(index,seed){
  let value=.45;
  const points=Array.from({length:66},(_,i)=>{
    const n=i+seed;
    value=value*.62+(.63+Math.sin(n*.16+index)*.16+Math.cos(n*.72)*.11+Math.sin(n*1.57)*.17)*.38;
    return [i*6,Math.round((1-value)*72+index*8)];
  });
  const stroke=points.map(([x,y],i)=>(i?'H'+x+'V':'M'+x+' ')+y).join('');
  return `<svg viewBox="0 0 390 82" preserveAspectRatio="none" aria-hidden="true"><path fill="none" stroke="var(--stroke)" stroke-dasharray="3 3" d="M0 20H390M0 40H390M0 60H390"/><path fill="currentColor" opacity=".1" d="${stroke}V82H0Z"/><path fill="none" stroke="currentColor" stroke-width="1.65" d="${stroke}"/></svg>`;
}
function monitor(seed=1){
  const local=machine().local;
  return `<div class="monitor"><h4>${local?'Apple M4 Pro':'NVIDIA A100-SXM4-80GB'}</h4>${[
    ['aqua',local?'CPU':'GPU 0',78+Math.round(5*Math.cos(seed)),local?'3.5 GHz':'64°C',local?'12 cores':'296 W / 400 W'],
    ['purple','Memory',local?51:72,local?'12.4 GiB':'57.6 GiB',local?'24 GiB':'80 GiB']
  ].map(([color,title,value,left,right],i)=>`<section class="meter ${color}"><div><b>${title}</b><b>${value}%</b></div>${series(i,seed)}<div class="muted"><span>${left}</span><span>${right}</span></div></section>`).join('')}<table><thead><tr><th>PID</th><th>Process</th><th>Usage</th></tr></thead><tbody><tr><td>18332</td><td class="leaf">train.py</td><td>82.1%</td></tr><tr><td>18289</td><td>python</td><td>6.4%</td></tr><tr><td>18155</td><td>zsh</td><td>0.1%</td></tr></tbody></table></div>`;
}
function training(){
  const lines=[2.104,1.421,1.054,.835,.761,.604,.542,.482];
  return `<div class="out"><span class="sky">Aurora</span>  <span class="muted">/  LoRA  ·  bf16</span>
Loaded 24,960 samples
Using CUDA device 0

${lines.map((x,i)=>`<span class="muted">epoch 0${i+1}/08</span>  loss <span class="aqua">${x.toFixed(3)}</span>  <span class="purple">${'▁▂▃▄▅▆▇█'.slice(0,i+1)}</span>`).join('\n')}

<span class="leaf">✓</span> Saved outputs/weights.pt
<span class="leaf">✓</span> Saved outputs/evaluation.md</div>`;
}
function result(e){
  if(e.message) return `<div class="out ${e.error?'rose':'muted'}">${esc(e.message)}</div>`;
  const cmd=e.cmd.trim(), [prog,...args]=cmd.split(/\s+/);
  if (!cmd) return '';
  if(prog==='fastfetch'||prog==='neofetch') return fastfetch();
  if(['ls','ll','eza','lsd'].includes(prog)) return listing(e.target||e.cwd);
  if(['nvtop','top','htop','btop','nvidia-smi'].includes(prog))return monitor();
  if(/^python3? train\.py/.test(cmd))return training();
  if(prog==='retty'&&args[0]==='send')return `<div class="out"><span class="leaf">✓</span> ${esc(e.file||'evaluation.md')}  <span class="muted">→</span> <button class="link" data-do="inbox">${L('桌面收件箱','Desktop inbox')}</button></div>`;
  if(prog==='git'&&args[0]==='status')return `<div class="out">On branch <span class="purple">main</span>
Your branch is up to date with 'origin/main'.

<span class="leaf">nothing to commit, working tree clean</span></div>`;
  if(prog==='help'||prog==='retty')return `<div class="out"><span class="sky">${L('交互稿命令 · 仅在本页演示','Prototype commands · run locally in this page')}</span>
fastfetch  ls  pwd  cd  clear  git status  nvtop
python train.py   <span class="aqua">retty send outputs/evaluation.md</span></div>`;
  if(prog==='cd')return '';
  let output;
  if(prog==='pwd')output=absolute(e.cwd);
  else if(prog==='whoami')output=machine().user;
  else if(prog==='hostname')output=machine().host;
  else if(prog==='echo')output=args.join(' ').replace(/^['"]|['"]$/g,'');
  else if(prog==='uname')output=machine().local?'Darwin arm64':'Linux 6.8.0-52-generic x86_64';
  else if(prog==='cat'&&args[0]==='README.md')output='# '+workspace().name+'\n\n'+L('输入 ls 查看文件，使用 retty send README.md 试收文件。','Use ls to list files or retty send README.md to try a delivery.');
  else output=L('网页仅演示部分命令。输入 help 查看可用操作。','This prototype supports a few commands. Enter help to list them.');
  return `<div class="out">${esc(output)}</div>`;
}
function absolute(path){return path.replace(/^~/,(machine().local?'/Users/':'/home/')+machine().user)}
function resolveDir(cwd,arg){
  if (!arg||arg==='~')return '~';
  const base=arg.startsWith('~')||arg.startsWith('/')?[]:cwd.split('/');
  for(const part of arg.split('/')){
    if(part==='.'||!part)continue;
    if(part==='..')base.pop();
    else base.push(part);
  }
  return (base[0]==='~'?'':'/')+base.join('/');
}
function runLine(t,line){
  if(!t)return;
  const cmd=line.trim(), [prog,...args]=cmd.split(/\s+/);
  t.input=''; t.line=-1;t.draft='';
  if(cmd)t.history=[...t.history.slice(-99),cmd];
  if(prog==='exit'){closeTab(t.id);return}
  if(prog==='clear'||cmd==='reset'){t.entries=[];showPanes();focusShell();return}
  const entry={cmd,cwd:t.cwd};
  if(prog==='cd'){
    t.cwd=resolveDir(t.cwd,args[0]);
    t.title=t.cwd.split('/').at(-1).replace(/^~$/,'zsh')||'zsh';
  } else if(prog==='ls'){
    const dest=args.find(v=>!v.startsWith('-'));
    if(dest)entry.target=resolveDir(t.cwd,dest);
  } else if(prog==='retty'&&args[0]==='send'){
    const file=args.slice(1).join(' ').replace(/^['"]|['"]$/g,'').split('/').at(-1);
    if(!file){entry.message='retty send outputs/evaluation.md';entry.error=true}
    else if(!machine().local&&!machine().daemon){
      entry.message=L('普通 SSH 会话不支持收件。请在连接详情中开启会话托管。','Enable session hosting in Connection to receive files.');entry.error=true;
    }else{entry.file=file;receiveDemo(file)}
  }
  t.entries=[...t.entries.slice(-79),entry];
  t.scroll=Infinity;
  showTabs();showPanes();focusShell();
}
function mirror(input,t){
  const view=input.previousElementSibling;
  const pos=input.selectionStart??input.value.length;
  const text=t.input=input.value, end=input.selectionEnd;
  if (end>pos) view.innerHTML=esc(text.slice(0,pos))+'<mark>'+esc(text.slice(pos,end))+'</mark>'+esc(text.slice(end));
  else {
    const next=Array.from(text.slice(pos))[0]||'';
    view.innerHTML=esc(text.slice(0,pos))+`<span class="caret-block">${esc(next)}</span>`+esc(text.slice(pos+next.length));
  }
}
function bindScreen(pane,t){
  const screen=pane.querySelector('.screen');
  const input=screen.querySelector('.cmd');
  screen.scrollTop=t.scroll;
  screen.addEventListener('scroll',()=>{if(screen.isConnected)t.scroll=screen.scrollTop},{passive:true});
  input.setSelectionRange(t.input.length,t.input.length);
  mirror(input,t);
  for(const ev of ['input','keyup','select','click','focus'])input.addEventListener(ev,()=>mirror(input,t));
  input.addEventListener('input',()=>{
    t.line=-1;screen.scrollTop=screen.scrollHeight;
  });
  input.addEventListener('keydown',e=>{
    if(e.isComposing)return;
    if(e.key==='Enter'){e.preventDefault();runLine(t,input.value);return}
    if(e.key==='ArrowUp'||e.key==='ArrowDown'){
      e.preventDefault();
      if(t.line===-1)t.draft=input.value;
      t.line=Math.max(-1,Math.min(t.history.length-1,t.line+(e.key==='ArrowUp'?1:-1)));
      input.value=t.line<0?t.draft:t.history.at(-1-t.line);
      input.setSelectionRange(input.value.length,input.value.length);
      mirror(input,t);
    }else if(e.key==='Tab'&&input.value&&!e.shiftKey){
      const part=input.value.split(' ').at(-1), match=[...items(t.cwd),'fastfetch','retty send outputs/evaluation.md','git status'].find(x=>x.startsWith(part));
      if(match&&part){e.preventDefault();input.value+=match.slice(part.length);mirror(input,t)}
    }else if(e.ctrlKey&&e.key==='l'){e.preventDefault();runLine(t,'clear')}
    else if(e.ctrlKey&&e.key==='c'&&!window.getSelection()?.toString()){e.preventDefault();input.value='';mirror(input,t)}
  });
  input.addEventListener('focus',()=>{if(workspace().active!==t.id)focusPane(t.id)});
  screen.addEventListener('click',e=>{
    if(e.target.closest('button,input')||window.getSelection()?.toString())return;
    input.focus({preventScroll:true});
  });
}
function canSplit(){return $('#panes').clientWidth>=668}
function dual(){return workspace().pair.length===2&&canSplit()}
function renderPane(t,pair){
  const head=pair?`<div class="pane-label" data-do="focus-pane" data-value="${t.id}">${ico(t.kind==='monitor'?'activity':'terminal',14)}<span class="ellipsis">${esc(t.title)}</span>${iconBtn('only', 'maximize-2', L('单独显示','Show only this pane'),t.id,'',14)}</div>`:'';
  return `<section class="pane ${workspace().active===t.id?'focused':''}" data-id="${t.id}">${head}<div class="screen">${t.entries.map(e=>`<div class="entry">${prompt(e.cwd,e.cmd)}${result(e)}</div>`).join('')}<div class="entry edit">${prompt(t.cwd,t.input,true)}</div></div></section>`;
}
function showPanes(){
  const w=workspace(),pane=$('#panes'), split=dual();
  const tabs=split?w.pair.map(current):[current()];
  pane.innerHTML=tabs.map(t=>renderPane(t,split)).join(`<div class="pane-splitter" role="separator" tabindex="0" aria-label="${L('调整分屏宽度','Resize panes')}" aria-orientation="vertical" aria-valuemin="30" aria-valuemax="70"></div>`);
  if(split) {
    const divider=$('.pane-splitter');
    function resize(r){
      w.ratio=Math.max(.3,Math.min(.7,r));
      $('.pane').style.flex='0 0 '+(w.ratio*100)+'%';
      divider.setAttribute('aria-valuenow',Math.round(w.ratio*100));
      dimensions();
    }
    resize(w.ratio);
    divider.onpointerdown=e=>{divider.setPointerCapture(e.pointerId);divider.classList.add('dragging')};
    divider.onpointermove=e=>{
      if(divider.hasPointerCapture(e.pointerId)){
        const rect=pane.getBoundingClientRect();resize((e.clientX-rect.left)/rect.width);
      }
    };
    divider.onlostpointercapture=()=>divider.classList.remove('dragging');
    divider.ondblclick=()=>resize(.5);
    divider.onkeydown=e=>{if(e.key==='ArrowLeft'||e.key==='ArrowRight'){e.preventDefault();resize(w.ratio+(e.key==='ArrowLeft'?-.02:.02))}};
  }
  $$('.pane').forEach((el,i)=>bindScreen(el,tabs[i]));
  dimensions();
  if(S.find)highlight();
}
function dimensions(){
  const el=$('.pane.focused .screen'),out=$('#dimensions');
  if(!el||!out)return;
  const css=getComputedStyle(el);
  const width=el.clientWidth-parseFloat(css.paddingLeft)-parseFloat(css.paddingRight);
  const height=el.clientHeight-parseFloat(css.paddingTop)-parseFloat(css.paddingBottom);
  const measure=dimensions.ctx??=document.createElement('canvas').getContext('2d');
  measure.font=css.fontSize+' '+css.fontFamily;
  out.textContent=Math.max(1,Math.floor(width/measure.measureText('M').width))+' × '+Math.max(1,Math.floor(height/parseFloat(css.lineHeight)));
}
function focusShell(force=false){
  if(S.layer||S.find||S.menu||S.away||(!force&&matchMedia('(pointer:coarse)').matches))return;
  $('.pane.focused .cmd')?.focus({preventScroll:true});
}
