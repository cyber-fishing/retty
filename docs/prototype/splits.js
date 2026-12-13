// A group is a view of existing tab IDs, never a copy of their screen buffers.
function groupOf(id=workspace().active) {
  return workspace().groups.find(g=>g.members.includes(id));
}
function units() {
  const seen=new Set();
  return workspace().tabs.flatMap(t=>{
    const g=groupOf(t.id);
    if(!g)return [t];
    if(seen.has(g))return [];
    seen.add(g);return [current(g.focus)];
  });
}
function dual(){return !!groupOf()}
function columnsFor(ids,layout) {
  if(!ids.length)return [];
  const count=layout==='row'?ids.length:layout==='stack'?1:Math.ceil(Math.sqrt(ids.length));
  const result=[];
  for(let c=0,start=0;c<count;c++) {
    const end=Math.floor(ids.length*(c+1)/count);
    result.push(ids.slice(start,end));start=end;
  }
  return result;
}
function groupTab(t){
  const group=groupOf(t.id),focus=workspace().active===t.id;
  const title=group?group.members.map(id=>current(id).title).join('  /  '):t.title;
  const close=group?L('拆分为独立标签，保留终端','Ungroup and keep terminals'):L('关闭 ','Close ')+t.title;
  return `<div class="tab ${focus?'active':''} ${group?'group-tab':''}" data-id="${t.id}">
    <button class="close-tab" ${act(group?'dissolve':'close-tab',t.id)} ${tip(close,!group&&focus?'⌘W':'')}>${ico('x',14)}${ico(group?'columns-2':t.kind==='monitor'?'activity':t.kind==='train'?'file-code':'terminal',15)}</button>
    <button class="tab-label" role="tab" aria-selected="${focus}" ${act('tab',t.id)} ${group?tip(title):''}>${group?ico('columns-2',14):''}<span class="ellipsis">${esc(group?current(group.members[0]).title:t.title)}</span>${group?`<span class="tab-count">+${group.members.length-1}</span>`:''}</button>
  </div>`;
}
function split(){
  hideFind();
  const w=workspace(),g=groupOf();
  S.pick={editing:g,layout:g?.layout||'grid',selected:g?[...g.members]:[w.active],options:w.tabs.filter(t=>!groupOf(t.id)||groupOf(t.id)===g)};
  openLayer('compose');
}
function picker(){
  const p=S.pick, n=p.selected.length;
  const title=p.editing?L('调整分屏','Edit split'):L('组合分屏','Create split');
  const left=p.editing?action('dissolve',L('拆分为独立标签','Ungroup'),p.editing.focus,'link first'):'';
  const instructions=n<2?(n?L('再选一个标签','Select one more tab'):L('选择至少两个标签','Select at least two tabs')):L('已选 '+n+' 个标签',n+' tabs selected');
  return heading(title,'columns-2')+
    `<div class="compose-layout"><div class="pick-list">
       <div class="pick-heading">${instructions}</div>
       <div id="pick-rows">${p.options.map(t=>{
          const order=p.selected.indexOf(t.id);
          return `<button class="pick-row ${order<0?'':'picked'}" ${act('pick-tab',t.id)} aria-pressed="${order>=0}"><span class="check-order">${order<0?'':order+1}</span>
          <span class="pick-name"><b class="ellipsis">${esc(t.title)}</b><small class="ellipsis">${t.fresh?L('确认后新建','Created on confirmation'):esc(t.cwd)}</small></span></button>`;
       }).join('')}</div>
       ${action('add-pick',L('新建终端','New terminal'),'','link first','plus')}
     </div><div class="pick-preview">
       ${segments('pick-layout',[['grid',L('平铺','Grid'),'layout-grid'],['row',L('左右','Side by side'),'columns-2'],['stack',L('上下','Stack'),'columns-2']],p.layout)}
       <div class="pick-map">${columnsFor(p.selected,p.layout).map(column=>`<div class="map-column">${column.map(id=>{
          const item=p.options.find(t=>t.id===id);
          return `<div class="map-cell"><span>${p.selected.indexOf(id)+1}</span><b class="ellipsis">${esc(item.title)}</b></div>`
       }).join('')}</div>`).join('')||ico('columns-2',26)}</div>
       <div class="subtle">${L('按选择顺序排列，取消勾选可移出分屏。','Select in display order. Deselect a tab to remove it.')}</div>
     </div></div>`+cancelSave('apply-split',p.editing?L('更新分屏','Update split'):L('组合分屏','Create split'),left,n<2);
}
function updatePicker(id,layout=false){
  const scrollEl=$('#pick-rows'),scroll=scrollEl.scrollTop;
  const p=S.pick;
  if(layout)p.layout=id;
  else if(p.selected.includes(id))p.selected=p.selected.filter(t=>t!==id);
  else p.selected.push(id);
  renderLayer(false);
  $('#pick-rows').scrollTop=scroll;
  const row=$('#layer [data-value="'+id+'"]');
  row?.focus({preventScroll:true});row?.scrollIntoView({block:'nearest'});
  motion($('.pick-map'),{opacity:.72,transform:'scale(.976)'},270);
}
function addPick(){
  const t=shell('zsh',current().cwd);t.fresh=true;
  S.pick.options.push(t);
  updatePicker(t.id);
}
function applySplit(){
  const w=workspace(),p=S.pick, members=p.selected;
  if(members.length<2)return;
  for(const t of p.options)if(t.fresh&&members.includes(t.id)){delete t.fresh;w.tabs.push(t)}
  const same=p.editing&&p.editing.layout===p.layout&&p.editing.members.join()===members.join();
  w.groups=w.groups.filter(g=>g!==p.editing);
  w.active=members.includes(w.active)?w.active:members[0];
  w.groups.push({members,focus:w.active,layout:p.layout,zoom:false,sizes:same?p.editing.sizes:{}});
  closeLayer();motion($('#panes'),{opacity:.65,transform:'translateY(6px)'},330);
}
function dissolve(id){
  const g=groupOf(id);
  if(!g)return;
  workspace().groups=workspace().groups.filter(group=>group!==g);
  if(S.layer)closeLayer();
  else{refresh();focusShell()}
  notice(L('已拆分，终端仍在运行','Ungrouped. All terminals are still running.'));
}
function onlyPane(id){
  const group=groupOf(id);if(!group)return;
  group.zoom=!group.zoom;group.focus=id;
  chooseTab(id);
}
function divider(key,index,row=false){
  return `<div class="pane-splitter ${row?'horizontal':''}" data-key="${key}" data-index="${index}" role="separator" tabindex="0" aria-label="${L('调整分屏比例','Resize panels')}" aria-orientation="${row?'horizontal':'vertical'}"></div>`;
}
function bindDivider(handle,group){
  const horizontal=handle.classList.contains('horizontal');
  const {key,index}=handle.dataset;
  const i=+index;
  const items=[...handle.parentElement.children].filter(c=>!c.classList.contains('pane-splitter'));
  const axis=horizontal?'height':'width';
  const pointer=horizontal?'clientY':'clientX';
  const weights=group.sizes[key]??=items.map(()=>1);
  function draw(){
    for(let i=0;i<items.length;i++)items[i].style.flex=weights[i]+' 1 0px';
    handle.setAttribute('aria-valuenow',Math.round(weights[i]*100/(weights[i]+weights[i+1])));
    dimensions();
  }
  draw();
  let initial;
  function begin(point){
    const a=items[i].getBoundingClientRect()[axis],b=items[i+1].getBoundingClientRect()[axis];
    initial={point,ratio:a/(a+b),span:a+b,sum:weights[i]+weights[i+1]};
  }
  function resize(next){
    const min=Math.min(.4,(horizontal?95:177)/initial.span);
    weights[i]=initial.sum*Math.max(min,Math.min(1-min,next));
    weights[i+1]=initial.sum-weights[i];draw();
  }
  handle.onpointerdown=e=>{begin(e[pointer]);handle.setPointerCapture(e.pointerId);handle.classList.add('dragging')};
  handle.onpointermove=e=>{if(handle.hasPointerCapture(e.pointerId))resize(initial.ratio+(e[pointer]-initial.point)/initial.span)};
  handle.onlostpointercapture=()=>handle.classList.remove('dragging');
  handle.ondblclick=()=>{begin(0);resize(.5)};
  handle.onkeydown=e=>{
    if(['ArrowLeft','ArrowRight','ArrowUp','ArrowDown'].includes(e.key)){
      e.preventDefault();begin(0);resize(initial.ratio+(['ArrowLeft','ArrowUp'].includes(e.key)?-.035:.035));
    }
  };
}
function showPanes(){
  const pane=$('#panes'), g=groupOf();
  const columns=g&&!g.zoom?columnsFor(g.members,g.layout):[[workspace().active]];
  if(!g)pane.innerHTML=renderPane(current(),false);
  else pane.innerHTML=columns.map((ids,c)=>`${c?divider('x',c-1):''}<div class="pane-column">${ids.map((id,r)=>`${r?divider('y'+c,r-1,true):''}${renderPane(current(id),true)}`).join('')}</div>`).join('');
  for(const d of $$('.pane-splitter'))bindDivider(d,g);
  for(const el of $$('.pane'))bindScreen(el,current(el.dataset.id));
  dimensions();if(S.find)highlight();
}
