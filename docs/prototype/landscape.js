// One scene at two resolutions. The terminal version uses a small grid like an ANSI image.
function dusk(canvas, pixel = false) {
  const ctx = canvas.getContext('2d', { alpha: false });
  const scale = Math.min(1.7, window.devicePixelRatio || 1);
  const w = canvas.width = pixel ? 96 : Math.round(innerWidth * scale);
  const h = canvas.height = pixel ? 64 : Math.round(innerHeight * scale);
  const ratio = Math.min(w / 1.52, h);
  const line = Math.round(h * .702);
  const sx = Math.round(w * (pixel ? .63 : .35));
  const sy = Math.round(h * .405);
  const sr = Math.round(ratio * .099);
  let seed = 87777;
  function random() {
    seed = 16807 * seed % 2147483647;
    return seed / 2147483647;
  }
  function gradient(c, colors) {
    for (const [at, color] of colors) c.addColorStop(at, color);
    return c;
  }
  function fill(color, x, y, width, height) {
    ctx.fillStyle = color;
    ctx.fillRect(Math.round(x), Math.round(y), Math.round(width), Math.round(height));
  }
  const sky = gradient(ctx.createLinearGradient(0,0,0,line), pixel ? [
    [0,'#26254e'],[.23,'#5355a8'],[.45,'#9a7ed4'],[.63,'#fa9da9'],
    [.8,'#ffbd91'],[1,'#ffdda5']
  ] : [[0,'#313653'],[.21,'#535983'],[.44,'#8076a2'],[.66,'#cc8f9f'],[.85,'#ffa880'],[1,'#ffd5a4']]);
  fill(sky, 0, 0, w, h);
  const halo = gradient(ctx.createRadialGradient(sx,sy,0,sx,sy,ratio*.55),[
    [0,'#ffe6aecc'],[.38,'#fe9c8540'],[1,'#ff618300']
  ]);
  fill(halo, 0, 0, w, h);
  // High clouds, horizontal and sparse.
  for (let i=0; i<(pixel?23:100); i++) {
    const x = random()*w, y = (.16+random()*.395)*h;
    const span = random()*.16*w;
    if (pixel) {
      fill(y<h*.29?'#a48be571':'#ffb9b4a1', x, y, span, 1);
      if(i%3===1) fill('#ffcbb288',x+span*.5,y-1,span*.66,1);
    } else {
      const glow=gradient(ctx.createLinearGradient(x-span,y,x+span,y), [[0,'#ffbfa000'],[.6,'#ffc6ac16'],[1,'#ffc6ac00']]);
      fill(glow,x-span,y,span*2,random()*.002*h+1);
    }
  }
  for (let i=0;i<(pixel ? 38 : Math.round(w*h/2700));i++) {
    const x = Math.round(random()*w), y = Math.round(random()*random()*h*.42);
    ctx.globalAlpha = (.24 + random()*.74) * (1 - y/h*1.85);
    fill('#fff1ff',x,y,pixel ? 1 : scale,pixel ? 1 : scale);
    if (i%29===0) {
      ctx.globalAlpha *= .68;
      fill('#fff6ff',x-1,y,3,1);
      fill('#fff6ff',x,y-1,1,3);
    }
  }
  ctx.globalAlpha = 1;
  for (let dy=-sr;dy<=sr;dy++) {
    const r = Math.round(Math.sqrt(sr*sr-dy*dy));
    fill(dy > sr*.68 ? '#ffdaa7' : '#ffebbf',sx-r,sy+dy,r*2+1,1);
  }
  if(pixel) {
    fill('#ffc3b5',sx-10,sy+3,7,1);
    fill('#ffd1ae',sx+2,sy+5,10,1);
  }
  function ridge(profile, noise) {
    const top = new Float32Array(w);
    for(let x=0; x<w; x++){
      const p=x/w*(profile.length-1), n=Math.floor(p);
      top[x]=(profile[n]+(profile[n+1]-profile[n])*(p-n))*h;
    }
    for(let span=Math.round(w/13);span>=1;span=Math.floor(span/2)){
      let a=random()-.5;
      for(let start=0;start<w;start+=span){
        const b=random()-.5;
        for(let x=start;x<start+span && x<w;x++) top[x] += (a+(b-a)*(x-start)/span)*noise*h;
        a=b;
      }
      noise*=.63;
    }
    return top.map(y=>Math.round(y));
  }
  function mountains(profile,color,roughness,lit) {
    const tops=ridge(profile,roughness);
    for(let x=0;x<w;x++){
      const y=tops[x];
      fill(color,x,y,1,line-y+1);
      if (lit) {
        const tilt=(tops[Math.max(0,x-1)]-tops[Math.min(w-1,x+1)])*(x<sx?-1:1);
        if(tilt>0) fill(lit,x,y,1,Math.abs(tilt)*random()*1.5+random()*h*.015);
      }
    }
    return tops;
  }
  mountains([.47,.45,.51,.39,.51,.43,.52,.50,.53,.47,.42,.5,.42,.38,.51],
            pixel?'#ad79ad':'#956f90',.065,pixel?'#ffbab5':'#f5a9957e');
  mountains([.42,.5,.52,.47,.57,.48,.56,.55,.6,.52,.55,.47,.37,.45,.39],
            pixel?'#775da4':'#695b81',.057,pixel?'#ce8fb1':'#de96a250');
  mountains([.35,.39,.46,.54,.58,.56,.61,.65,.62,.59,.54,.53,.48,.52,.4],
            pixel?'#4e498a':'#484870',.041,pixel?'#8a6dae':'#957ba250');
  const pine=(x,y,size,color)=>{
    size=Math.round(size);
    fill(color,x,y-size,pixel?1:Math.max(1,size*.02),size+2);
    for(let row=2;row<size;row++){
      const width = Math.round((.11+random()*.17)*row);
      if(pixel && row%3===1) continue;
      fill(color,x-width,y-size+row,width*2+1,1);
    }
  };
  const edge = pixel ? '#2a3063' : '#303658';
  const tops=mountains([.41,.51,.56,.62,.65,.68,.69,.7,.69,.68,.66,.61,.56,.5,.47],edge,.025);
  for(let x=0;x<w;x+=pixel?2:1){
    if(Math.abs(x/w-.52)>.13) pine(x,tops[x]+2,(random()+.22)*Math.abs(x/w-.5)*.095*h,edge);
  }
  const water=gradient(ctx.createLinearGradient(0,line,0,h),[
    [0,pixel?'#ee8caa':'#af819f'],[.26,pixel?'#9671b6':'#655d85'],
    [.7,pixel?'#494785':'#323550'],[1,pixel?'#303368':'#24263f']
  ]);
  fill(water,0,line,w,h-line);
  for(let y=line+1; y<h; y++) {
    const offset = (y-line)/(h-line);
    const length = (1-offset)*.08*w+random()*.045*w;
    if (random()>.25) fill(pixel?'#ffbf94':'#ffc09b6d',sx-length*random(),y,length,1);
    for(let i=0;i<(pixel?7:20);i++){
      fill(random()>.5?'#ffd1da4a':'#403a8545',random()*w,y,random()*w*.075,1);
    }
  }
  const trees=(profile,colour,height,density)=>{
    const tops=ridge(profile,.027);
    for(let x=0;x<w;x++){
      const y=tops[x];
      if(y>=h) continue;
      fill(colour,x,y,1,h-y);
      if(random()<density) pine(x,y+2,(random()*.91+.12)*height*h,colour);
    }
  };
  trees([.63,.69,.73,.78,.89,1.16,1.2,1.13,.97,.84,.8,.69,.6],
        pixel?'#22244d':'#252a49',.14,.37);
  trees([.74,.79,.86,.95,1.01,1.23,1.18,1.08,1.01,.92,.89,.8,.68],
        pixel?'#13172d':'#151b31',.26,.22);
  if(pixel){
    pine(5,53,24,'#13172d'); pine(12,54,15,'#13172d');
    pine(89,55,23,'#13172d'); pine(82,56,14,'#13172d');
  } else {
    const shade=gradient(ctx.createLinearGradient(0,.76*h,0,h),[[0,'#10152a00'],[1,'#0c0f21b0']]);
    fill(shade,0,0,w,h);
    const grain = document.createElement('canvas');
    grain.width=grain.height=180;
    const gc=grain.getContext('2d'), bits=gc.createImageData(180,180);
    for(let i=0;i<bits.data.length;i+=4) {
      const v=random()*255;
      bits.data[i]=bits.data[i+1]=bits.data[i+2]=v;bits.data[i+3]=13;
    }
    gc.putImageData(bits,0,0);
    ctx.fillStyle=ctx.createPattern(grain,'repeat');ctx.fillRect(0,0,w,h);
  }
}
const iconScene=document.createElement('canvas');
dusk(iconScene,true);
const duskArt=iconScene.toDataURL();
dusk(document.querySelector('#horizon'));
let paintTimer;
window.addEventListener('resize',()=>{
  clearTimeout(paintTimer);
  paintTimer=setTimeout(()=>dusk(document.querySelector('#horizon')),140);
});
