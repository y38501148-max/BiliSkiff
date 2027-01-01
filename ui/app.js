'use strict';
const $ = id => document.getElementById(id);
const all = selector => [...document.querySelectorAll(selector)];
const send = (cmd, values = {}) => window.ipc.postMessage(JSON.stringify({cmd,...values}));
const el = (tag, text = '', className = '') => {
  const node = document.createElement(tag);
  node.textContent = text;
  node.className = className;
  return node;
};
for (const node of all('[data-icon]')) {
  const ns = 'http://www.w3.org/2000/svg';
  const svg = document.createElementNS(ns,'svg');
  svg.setAttribute('class','ico');
  svg.setAttribute('aria-hidden','true');
  const use = document.createElementNS(ns,'use');
  use.setAttribute('href','#i-' + node.dataset.icon);
  svg.append(use);
  node.replaceWith(svg);
}

const themeMedia = matchMedia('(prefers-color-scheme: dark)');
const state = {
  view:'create', previous:'create', settings:{}, signed:false, authOnly:false, loginMode:null,
  batch:false, series:false, mode:'video', seq:0, loading:false, selected:[], draft:new Set(), preview:null,
  items:[], current:0, parsed:[], prepared:null, jobs:[], folderTarget:'output', lastFocus:null, audio:'auto'
};
const sources = () => $('url').value.trim().split(/\r?\n/).map(x=>x.trim()).filter(Boolean);
const setText = (id,text) => {$(id).textContent = text;};
const statusLabel = {queued:'等待中',running:'下载中',paused:'已暂停',stopping:'正在停止',cancelled:'已取消',needs_login:'需要登录',failed:'下载失败',completed:'已完成'};
const stageLabel = {resolve:'解析链接',video:'下载视频',audio:'下载音频',merge:'合并文件',verify:'完整性校验',extras:'保存附加文件'};
const qualityNames = {best:'最高可用', lowest:'最低可用',360:'360P',480:'480P',720:'720P','720p60':'720P 60 帧',1080:'1080P','1080+':'1080P 高码率','1080p60':'1080P 60 帧',2160:'4K'};
const qualityOrder = ['2160','1080p60','1080+','1080','720p60','720','480','360'];
const time = ms => {
  const n = Math.max(0,Math.round(ms/1000));
  const pad = n => String(n).padStart(2,'0');
  return (n>=3600 ? Math.floor(n/3600)+':' : '')+pad(Math.floor(n/60)%60)+':'+pad(n%60);
};
const bytes = n => n>=1073741824 ? (n/1073741824).toFixed(2)+' GiB' : n>=1048576 ?
  (n/1048576).toFixed(1)+' MiB' : Math.round(n/1024)+' KiB';
let toastTimer;
function toast(text) {
  clearTimeout(toastTimer);
  setText('toast',text);
  $('toast').hidden=false;
  toastTimer=setTimeout(()=>$('toast').hidden=true,3600);
}
function choose(selector,attribute,value){
  for (const b of all(selector)){
    const active=b.dataset[attribute]===value;
    b.classList.toggle('active',active);
    b.setAttribute('aria-pressed',String(active));
  }
}
function setTheme(theme){
  document.documentElement.dataset.theme=theme==='system'?(themeMedia.matches?'dark':'light'):theme;
}
themeMedia.addEventListener('change',()=>setTheme(state.settings.theme));
function setAuth(value){
  state.signed=value;
  $('account').classList.toggle('signed',value);
  setText('identity',value?'已登录':'登录 B 站');
}
function updateSpeed(){
  const s=state.settings;
  setText('speed',s.threads+' 线程  ·  '+(s.limit_kib?bytes(s.limit_kib*1024)+'/s':'不限速'));
}
function applySettings(s){
  state.settings=s;
  $('output').value=s.output;
  $('codec').value=s.codec;
  $('ipv6').checked=s.ipv6_only;
  state.audio=s.audio;
  setTheme(s.theme);
  updateSpeed();
  choices();
}
function loadPrefs(s){
  $('pref-dir').value=s.output;
  $('pref-ipv6').checked=s.ipv6_only;
  $('pattern').value=s.pattern;
  $('pref-codec').value=s.codec;
  $('pref-audio').value=s.audio;
  $('threads').value=String(s.threads);
  $('limit').value=s.limit_kib||'';
  $('theme').value=s.theme;
}
for (let i=1;i<=8;i++) $('threads').add(new Option(i+' 线程',String(i)));
for (const tag of ['title','part','author','id','page','quality']){
  const b=el('button','{'+tag+'}');
  b.onclick=()=>{
    const field=$('pattern');
    field.setRangeText(b.textContent,field.selectionStart,field.selectionEnd,'end');
    field.focus();
  };
  $('tokens').append(b);
}
$('save').onclick=()=>{
  const limit=Number($('limit').value);
  if(!Number.isInteger(limit)||limit<0||limit>1048576)return toast('请输入 0 到 1048576 之间的整数');
  send('settings',{settings:{output:$('pref-dir').value.trim(),theme:$('theme').value,threads:Number($('threads').value),
    pattern:$('pattern').value,ipv6_only:$('pref-ipv6').checked,limit_kib:limit,codec:$('pref-codec').value,audio:$('pref-audio').value}});
};
$('defaults').onclick=()=>loadPrefs({output:state.defaultDir,theme:'system',ipv6_only:false,threads:4,limit_kib:0,
  pattern:'{title} - {part} [{id}] [{quality}]',codec:'auto',audio:'auto'});
$('theme').onchange=()=>setTheme($('theme').value);
for(const b of all('.folder')){
  b.onclick=()=>{state.folderTarget=b.dataset.for;send('folder',{initial:$(state.folderTarget).value});};
}
function page(name){
  if(state.view==='prefs')setTheme(state.settings.theme);
  if(name==='prefs'){
    if(state.view!=='prefs')state.previous=state.view;
    loadPrefs(state.settings);
  }
  state.view=name;
  $('create').hidden=name!=='create';
  $('tasks').hidden=!['queue','finished'].includes(name);
  $('prefs').hidden=name!=='prefs';
  $('library').hidden=!['favorites','discover'].includes(name);
  choose('[data-page]','page',name==='discover'?'create':name);
  if(name==='favorites')showFolders();
  document.querySelector('main').scrollTop=0;
  if(!$('tasks').hidden){
    setText('task-title',name==='queue'?'下载队列':'已完成');
    $('search').value='';
    renderJobs();
    send('jobs');
  }
}
function newDownload(){
  if(state.prepared||state.view==='discover'||state.view==='finished'||state.view==='queue'){
    $('url').value='';invalidate();
  }
  page('create');
  $('url').focus();
}
for(const b of all('[data-page]'))b.onclick=()=>b.dataset.page==='create'?newDownload():page(b.dataset.page);
$('new').onclick=newDownload;
$('back').onclick=()=>page(state.previous);
$('advanced').onclick=$('speed').onclick=()=>page('prefs');
function choices(){
  const field=$('quality'), previous=field.value;
  const audio=state.mode==='audio';
  $('codec-label').hidden=$('codec-box').hidden=audio;
  setText('quality-label',audio?'音频音质':'视频画质');
  field.replaceChildren();
  if(audio){
    for(const [v,n] of [['auto','自动选择'],['best','最高可用'],['lowest','最低可用']])field.add(new Option(n,v));
    field.value=state.audio;
  }else{
    const formats=state.preview?.formats||[];
    const codec=$('codec').value;
    const found=new Set(formats.filter(f=>codec==='auto'||f.codec===codec).map(f=>f.quality));
    const list=qualityOrder.filter(q=>!formats.length||found.has(q));
    const best=qualityNames[list[0]];
    field.add(new Option(best&&formats.length?'最高可用 · '+best:'最高可用','best'));
    for(const q of list)field.add(new Option(qualityNames[q],q));
    field.add(new Option('最低可用','lowest'));
    if([...field.options].some(o=>o.value===previous))field.value=previous;
    else if(previous&&previous!=='auto')toast('该画质不可用，已选择最高可用画质');
    $('codec').querySelectorAll('option').forEach(o=>{
      o.disabled=o.value!=='auto'&&formats.length>0&&!formats.some(f=>f.codec===o.value);
    });
    if($('codec').selectedOptions[0]?.disabled){
      $('codec').value='auto';
      toast('当前分集没有所选编码，已切换为自动选择');
      choices();
    }
  }
}
$('quality').onchange=()=>{if(state.mode==='audio')state.audio=$('quality').value;};
$('codec').onchange=choices;
for(const b of all('[data-mode]'))b.onclick=()=>{
  state.mode=b.dataset.mode;
  choose('[data-mode]','mode',state.mode);
  choices();
};
$('opt-sub').onchange=()=>{$('sub-fields').hidden=!$('opt-sub').checked;};
const sourceLike=s=>/^(?:BV[A-Za-z0-9]{10}|(?:av|ss|ep|ml)\d+)$/.test(s)||/(?:https?:\/\/|(?:^|\s)(?:(?:www|m|space)\.)?(?:bilibili\.com|b23\.tv|bili2233\.cn)\/)/i.test(s);
const isKeyword=()=>sources().length===1&&!sourceLike(sources()[0]);
function folderId(value){
  if(/^ml\d+$/.test(value))return Number(value.slice(2));
  const medialist=value.match(/bilibili\.com\/medialist\/play\/ml(\d+)/);
  if(medialist)return Number(medialist[1]);
  if(/^(?:https?:\/\/)?space\.bilibili\.com\/\d+\/favlist/.test(value)){
    try{return Number(new URL(value.startsWith('http')?value:'https://'+value).searchParams.get('fid'));}catch{}
  }
  return 0;
}
let autoTimer;
function changed(auto=true){
  invalidate();
  const lines=sources();
  if(auto&&lines.length&&lines.every(sourceLike))autoTimer=setTimeout(()=>parse(),420);
}
function canQueue(){
  if(state.loading)return false;
  if(state.prepared)return true;
  if(!sources().length||isKeyword())return false;
  if(state.batch)return !state.parsed.length||state.parsed.some(r=>r.data&&!r.data.notice);
  if(!state.preview)return true;
  return state.selected.length>0&&(!state.preview.notice||state.preview.needs_login);
}
function submitLabel(){
  let text='开始下载';
  if(state.prepared)text=state.prepared;
  if(state.selected.length>1)text='下载 '+state.selected.length+(state.preview?.catalog.collection?' 个视频':state.preview?.catalog.entries[0].ep_id?' 集':' P');
  if(state.preview?.needs_login)text='登录后下载';
  if(state.batch&&state.parsed.length){
    const n=state.parsed.filter(r=>r.data&&!r.data.notice).length;
    text=n===state.parsed.length?'下载 '+n+' 条':'下载可用的 '+n+' 条';
  }
  setText('submit-label',text);
}
function setLoading(on){
  state.loading=on;
  $('parse').disabled=on||!sources().length;
  setText('parse-label',on?(state.items.length>1?(state.current+1)+' / '+state.items.length:'解析中…'):(isKeyword()||!sources().length?'搜索':'解析链接'));
  $('submit').disabled=!canQueue();
  $('pages').disabled=on;
  for(const button of all('#range select,#range button'))button.disabled=on;
  submitLabel();
}
function invalidate(){
  clearTimeout(autoTimer);
  state.seq++;
  state.originalPage=null;
  state.prepared=null;
  state.series=false;
  state.batch=sources().length>1;
  $('return-results').hidden=true;
  document.querySelector('.hero').classList.remove('prepared');
  document.querySelector('.hero').classList.toggle('batch',state.batch||$('url').value.includes('\n'));
  $('url').style.height=Math.min(144,Math.max(24,$('url').value.split(/\r?\n/).length*24))+'px';
  state.items=[];state.selected=[];state.preview=null;state.parsed=[];state.current=0;state.submitAfter=false;
  $('range').hidden=$('preview').hidden=$('batch-preview').hidden=$('bad-url').hidden=$('notice').hidden=true;
  $('poster').hidden=true;$('poster').removeAttribute('src');
  document.querySelector('.hero').classList.remove('ready');
  $('reset-url').hidden=!sources().length;
  setLoading(false);
  choices();
}
$('url').oninput=e=>changed(!e.isComposing);
$('url').onkeydown=e=>{
  if(e.key==='Enter'&&!e.isComposing&&!e.shiftKey){e.preventDefault();parse();}
};
$('reset-url').onclick=()=>{$('url').value='';invalidate();$('url').focus();};
$('paste').onclick=()=>send('paste');
$('ipv6').onchange=()=>{if(state.preview)refreshSelection(true);else if(!state.prepared)invalidate();};
function urlError(message){
  setText('bad-url',message);
  $('bad-url').hidden=false;
  setLoading(false);
}
function inspectNext(pageNumber){
  setLoading(true);
  send('inspect',{url:state.items[state.current],seq:++state.seq,page:pageNumber||null,cover:!state.batch,ipv6_only:$('ipv6').checked});
}
function parse(andSubmit=false){
  if(state.loading)return;
  const urls=[...new Set(sources())];
  clearTimeout(autoTimer);
  if(!urls.length){$('url').focus();return;}
  if(isKeyword()){searchSite('videos',urls[0]);return;}
  if(urls.length===1&&folderId(urls[0])){
    page('favorites');lib.requestedFolder=folderId(urls[0]);return;
  }
  if(urls.length>100)return urlError('一次最多处理 100 个链接');
  invalidate();
  state.items=urls;
  state.batch=urls.length>1;
  state.submitAfter=andSubmit;
  inspectNext();
}
$('parse').onclick=()=>parse();
function compactPages(pages){
  const chunks=[];
  for(let i=0;i<pages.length;i++){
    const start=pages[i];
    while(pages[i+1]===pages[i]+1)i++;
    chunks.push(start===pages[i]?String(start):start+'-'+pages[i]);
  }
  return chunks.join(',');
}
function available(first,last){
  return state.preview.catalog.entries.slice(first-1,last).filter(e=>!e.restricted).map(e=>e.page);
}
function renderSelection(){
  const c=state.preview.catalog;
  const n=c.entries.length, pages=state.selected;
  const unit=c.collection?'个视频':c.entries[0].ep_id?'集':'P';
  const continuous=pages.length&&pages.length===pages[pages.length-1]-pages[0]+1;
  setText('range-current',c.collection?'仅当前视频':unit==='集'?'仅当前集':'仅当前 P');
  document.querySelector('#range label').textContent=c.collection?'合集':unit==='集'?'集数':'分 P';
  const summary=pages.length?'已选 '+compactPages(pages)+' / '+n+' '+unit:'无可下载分集';
  setText('tags',n===1?'':pages.length===1?'共 '+n+' '+unit+'  ·  '+c.entries[pages[0]-1].title:summary);
  $('tags').className='line-clamp';$('tags').title=$('tags').textContent;
  $('pages').hidden=n===1;
  setText('pages-label',state.series?'自选 ('+pages.length+')':'选集 '+pages.length+' / '+n);
  $('range').hidden=!state.series||n<2;
  if(!$('range').hidden){
    for(const id of ['range-first','range-last']){
      const field=$(id);
      field.replaceChildren();
      if(!continuous){const custom=new Option('自选','');custom.disabled=true;field.add(custom);}
      for(const e of c.entries){
        const text=c.collection?e.page+'  '+e.title:unit==='集'?(e.title||'第 '+e.page+' 集'):'P'+e.page+'  '+e.title;
        const o=new Option(text,String(e.page));
        o.disabled=e.restricted;
        o.title=text;
        field.add(o);
      }
      field.value=continuous?String(id==='range-first'?pages[0]:pages[pages.length-1]):'';
      field.title=field.selectedOptions[0]?.text||'';
    }
  }
  submitLabel();
  $('submit').disabled=!canQueue();
}
function refreshSelection(force=false){
  renderSelection();
  if(!state.selected.length)return;
  if(force||state.preview.catalog.selected!==state.selected[0]){
    $('notice').hidden=$('bad-url').hidden=$('poster').hidden=true;
    inspectNext(state.selected[0]);
  }
}
function setRange(first,last){
  const pages=available(first,last);
  if(!pages.length)return toast('所选区间没有可下载的分集');
  state.selected=pages;
  refreshSelection();
  if(pages.length<last-first+1)toast('已排除 '+(last-first+1-pages.length)+' 集不可下载的内容');
}
$('range-first').onchange=()=>{
  const a=Number($('range-first').value)||state.selected[0];
  setRange(a,Math.max(a,Number($('range-last').value)||state.selected[state.selected.length-1]));
};
$('range-last').onchange=()=>{
  const b=Number($('range-last').value)||state.selected[state.selected.length-1];
  setRange(Math.min(b,Number($('range-first').value)||state.selected[0]),b);
};
$('range-all').onclick=()=>setRange(1,state.preview.catalog.entries.length);
$('range-current').onclick=()=>setRange(state.originalPage,state.originalPage);
function preview(payload){
  if(payload.seq!==state.seq)return;
  const p=payload.data;
  if(state.batch){
    state.parsed.push({data:p,error:payload.error,needs_login:payload.needs_login});
    if(++state.current<state.items.length){inspectNext();return;}
    const box=$('batch-preview');box.replaceChildren();
    state.parsed.forEach((r,i)=>{
      const line=el('p',(i+1)+'. '+(r.error||r.data.catalog.title)+(r.data?.notice?' · '+r.data.notice:''),'line-clamp');
      line.title=line.textContent;box.append(line);
    });
    box.hidden=false;
    const denied=state.parsed.filter(r=>r.error||r.data.notice).length;
    if(denied){
      state.submitAfter=false;
      $('notice').hidden=false;
      setText('notice-text',denied+' 条链接不可用');
      $('signin').hidden=state.signed||!state.parsed.some(r=>r.data?.needs_login||r.needs_login);
    }
  }else{
    if(payload.error){
      urlError(payload.error);
      $('submit').disabled=true;
      if(payload.needs_login)showLogin();
      return;
    }
    state.preview=p;
    const c=p.catalog, e=c.entries[c.selected-1];
    const initial=state.originalPage===null;
    state.series=c.entries.length>1;
    if(initial){
      state.originalPage=c.selected;
      if(state.series)state.submitAfter=false;
    }
    if(initial&&state.series&&/(?:^|\/)ss\d+(?:[/?#]|$)/.test(state.items[0]))state.selected=available(1,c.entries.length);
    else if(initial)state.selected=e.restricted?[]:[c.selected];
    else state.selected=state.selected.filter(n=>c.entries[n-1]&&!c.entries[n-1].restricted);
    if(initial&&state.series&&!state.selected.length)state.selected=available(1,c.entries.length).slice(0,1);
    if(state.selected.length&&state.selected[0]!==c.selected){inspectNext(state.selected[0]);return;}
    setText('video-title',c.title);$('video-title').title=c.title;
    setText('author',[c.author,e.ep_id?'ep'+e.ep_id:e.bvid].filter(Boolean).join('  ·  '));
    setText('duration',time(e.duration_ms));
    renderSelection();
    $('preview').hidden=false;
    $('notice').hidden=!p.notice;
    setText('notice-text',p.notice||'');
    $('signin').hidden=state.signed||!p.needs_login;
    document.querySelector('.hero').classList.add('ready');
    choices();
  }
  setLoading(false);
  if(p?.notice&&!state.batch){
    if(p.needs_login&&state.submitAfter)showLogin();
  }else if(state.submitAfter)submit();
  state.submitAfter=false;
}
function submit(){
  if(!canQueue())return;
  if(!state.prepared&&(!state.items.length||(!state.batch&&!state.preview))){parse(true);return;}
  if(state.preview?.needs_login){showLogin();return;}
  if(!$('output').value.trim())return toast('请选择保存位置');
  const s=state.settings;
  const items=!state.prepared&&state.batch?state.items.filter((_,i)=>state.parsed[i]?.data&&!state.parsed[i].data.notice):state.items;
  const requests=items.map(url=>({
    url,pages:state.batch||state.prepared?null:compactPages(state.selected),quality:state.mode==='audio'?'best':$('quality').value,
    mode:state.mode,audio:state.audio,codec:$('codec').value,threads:s.threads,limit_kib:s.limit_kib,ipv6_only:$('ipv6').checked,pattern:s.pattern,
    extras:{cover:$('opt-cover').checked,danmaku:$('opt-dm').checked,nfo:$('opt-nfo').checked,
      subtitle:$('opt-sub').checked?$('subtype').value:null,language:$('opt-sub').checked?($('language').value.trim()||null):null}
  }));
  $('submit').disabled=true;
  send('enqueue',{requests,output:$('output').value.trim()});
}
$('submit').onclick=submit;
const lib={seq:0,query:null,checked:new Map(),data:null,folders:[],folder:null,requestedFolder:0,author:null,scroll:0};
function showFolders(){
  $('favorites-login').hidden=state.signed;
  $('search-tools').hidden=$('folder-download').hidden=$('library-back').hidden=true;
  $('refresh-library').hidden=!state.signed;
  $('library-card').hidden=!state.signed;
  setText('library-title','我的收藏');
  if(state.signed)browse({kind:'folders',page:1});
}
$('favorites-signin').onclick=showLogin;
function searchSite(kind,word){
  word=word.trim();
  if(!word)return $('search-word').focus();
  if(word.length>100||/sessdata=/i.test(word))return toast('请输入视频名或 UP 主名');
  page('discover');
  $('search-word').value=word;
  browse({kind,keyword:word,page:1});
}
for(const b of all('[data-source]'))b.onclick=()=>searchSite(b.dataset.source,$('search-word').value);
$('search-go').onclick=()=>searchSite(lib.query?.kind==='authors'?'authors':'videos',$('search-word').value);
$('search-word').onkeydown=e=>{if(e.key==='Enter'&&!e.isComposing)$('search-go').click();};
$('refresh-library').onclick=()=>{if(lib.query)browse(lib.query);};
$('previous-page').onclick=()=>browse({...lib.query,page:lib.query.page-1},true);
$('next-page').onclick=()=>browse({...lib.query,page:lib.query.page+1},true);
$('library-back').onclick=()=>{
  if(lib.author){
    lib.author=null;
    renderLibrary();
  }else if(lib.query?.kind==='favorites')showFolders();
  else newDownload();
};
function browse(query,keep=false){
  if(!keep)lib.checked.clear();
  lib.author=null;
  lib.query=query;
  lib.data=null;
  const search=['authors','videos'].includes(query.kind);
  $('library-card').hidden=false;
  $('library-back').hidden=query.kind==='folders';
  $('refresh-library').hidden=search;
  $('search-tools').hidden=!search;
  $('folder-download').hidden=$('favorites-login').hidden=$('pagination').hidden=$('library-toolbar').hidden=true;
  choose('[data-source]','source',query.kind);
  setText('library-title',search?'搜索结果':query.kind==='favorites'?lib.folder.title:'我的收藏');
  $('library-list').replaceChildren(el('p','加载中…','status-text'));
  document.querySelector('main').scrollTop=0;
  send('browse',{query,seq:++lib.seq,ipv6_only:$('ipv6').checked});
}
function openFolder(folder){
  lib.folder=folder;
  browse({kind:'favorites',folder:folder.id,page:1});
}
function libraryReply(reply){
  if(reply.seq!==lib.seq)return;
  if(reply.error){
    $('library-list').replaceChildren(el('p',reply.error,'status-text error'));
    if(reply.needs_login){
      setAuth(false);
      if(state.view==='favorites')showFolders();
    }
    return;
  }
  lib.data=reply.data;
  if(lib.query.kind==='folders'){
    lib.folders=lib.data.folders;
    if(lib.requestedFolder){
      const target=lib.folders.find(f=>f.id===lib.requestedFolder);
      lib.requestedFolder=0;
      if(target){openFolder(target);return;}
      toast('当前账号中没有这个收藏夹');
    }
  }
  renderLibrary();
}
function videosOnPage(){return lib.author?.recent||lib.data?.videos||[];}
function selectedCount(){
  const available=videosOnPage().filter(v=>v.url);
  const n=available.filter(v=>lib.checked.has(v.url)).length;
  $('check-page').disabled=!available.length;
  $('check-page').checked=n>0&&n===available.length;
  $('check-page').indeterminate=n>0&&n<available.length;
  $('clear-selection').hidden=!lib.checked.size;
  $('library-choose').disabled=!lib.checked.size;
  setText('library-count',lib.checked.size?'已选 '+lib.checked.size+' 项':'共 '+(lib.author?available.length:lib.data.total)+' 项');
  for(const c of all('#library-list input[type=checkbox]'))c.checked=lib.checked.has(c.dataset.url);
}
function checkVideo(v,checked){
  if(!v.url)return;
  if(checked){
    if(lib.checked.size>=100&&!lib.checked.has(v.url))return toast('每次最多选择 100 条，整夹下载不限 100 条');
    lib.checked.set(v.url,v);
  }else lib.checked.delete(v.url);
}
$('check-page').onchange=()=>{
  for(const v of videosOnPage())checkVideo(v,$('check-page').checked);
  selectedCount();
};
$('clear-selection').onclick=()=>{lib.checked.clear();selectedCount();};
function listingRow(title,subtitle,action,handler){
  const row=el('div','','row'),meta=el('div','','grow');
  const name=el(handler?'button':'h3',title||'不可用',handler?'title-button line-clamp':'line-clamp');
  name.title=title;
  if(handler)name.onclick=handler;
  meta.append(name,el('p',subtitle,'line-clamp'));
  row.append(meta);
  if(handler){
    const button=el('button',action,'ghost');
    button.onclick=handler;row.append(button);
  }
  return row;
}
function renderLibrary(){
  const data=lib.data,kind=lib.query.kind;
  const frag=document.createDocumentFragment();
  const showVideos=!!lib.author||['favorites','videos'].includes(kind);
  $('library-toolbar').hidden=!showVideos||!videosOnPage().length;
  $('folder-download').hidden=kind!=='favorites'||!data.total;
  $('pagination').hidden=!!lib.author||(!data.more&&data.page===1);
  $('previous-page').disabled=data.page<=1;
  $('next-page').disabled=!data.more;
  setText('page-number','第 '+data.page+' 页');
  if(kind==='authors')setText('library-title',lib.author?lib.author.name+' · 近期投稿':'搜索结果');
  if(kind==='folders'){
    for(const f of data.folders){
      const row=listingRow(f.title,f.count+' 项','打开',()=>openFolder(f));
      const icon=el('span','','cover small');
      icon.append(document.querySelector('#output').previousElementSibling.cloneNode(true));
      row.prepend(icon);frag.append(row);
    }
  }else if(!showVideos){
    for(const a of data.authors){
      const row=listingRow(a.name,a.count.toLocaleString()+' 个投稿  ·  '+a.followers.toLocaleString()+' 位粉丝',
        '近期投稿',a.recent.length?()=>{lib.author=a;lib.checked.clear();renderLibrary();document.querySelector('main').scrollTop=0;}:null);
      row.prepend(el('div',Array.from(a.name)[0]||'UP','cover small avatar'));frag.append(row);
    }
  }else{
    for(const v of videosOnPage()){
      const row=listingRow(v.title,v.url?[v.author,v.url].filter(Boolean).join('  ·  '):'失效或非视频内容',
        '选择',v.url?()=>prepareVideos([v]):null);
      const box=el('input');
      box.type='checkbox';box.disabled=!v.url;box.dataset.url=v.url||'';
      box.setAttribute('aria-label','选择 '+v.title);
      box.onchange=()=>{checkVideo(v,box.checked);selectedCount();};
      const art=el('div','','cover'),img=el('img');
      img.dataset.url=v.url||'';img.hidden=true;img.alt='';
      art.append(document.querySelector('#preview .cover .ico').cloneNode(true),img,el('span',v.duration_ms?time(v.duration_ms):''));
      row.prepend(box,art);
      if(!v.url)row.classList.add('unavailable');
      frag.append(row);
    }
  }
  if(!frag.childElementCount)frag.append(el('p',kind==='favorites'?'收藏夹为空':kind==='folders'?'没有收藏夹':'没有匹配的结果','status-text'));
  $('library-list').replaceChildren(frag);
  selectedCount();
}
function prepareVideos(videos,folder=null){
  lib.scroll=document.querySelector('main').scrollTop;
  lib.from=state.view;
  page('create');
  $('url').value=videos.map(v=>v.url).join('\n');
  invalidate();
  if(!folder&&videos.length===1){
    parse();
  }else{
    state.prepared=folder?'下载整个收藏夹':'下载 '+videos.length+' 条';
    state.items=folder?['ml'+folder.id]:videos.map(v=>v.url);
    document.querySelector('.hero').classList.add('prepared');
    const box=$('batch-preview');
    box.replaceChildren();
    if(folder)box.append(el('h2',folder.title),el('p','共 '+folder.count+' 项'));
    else videos.forEach((v,i)=>box.append(el('p',(i+1)+'. '+v.title,'line-clamp')));
    box.hidden=false;
    setLoading(false);
  }
  $('return-results').hidden=false;
  setText('return-results',lib.from==='favorites'?'返回收藏':'返回搜索结果');
}
$('library-choose').onclick=()=>prepareVideos([...lib.checked.values()]);
$('folder-download').onclick=()=>prepareVideos([],lib.folder);
$('return-results').onclick=()=>{
  if(!lib.data){newDownload();return;}
  page('discover');
  state.view=lib.from;
  choose('[data-page]','page',lib.from==='favorites'?'favorites':'create');
  document.querySelector('main').scrollTop=lib.scroll;
};
function dialog(id,title,wide=false){
  state.lastFocus=document.activeElement;
  $('shell').inert=true;
  $('overlay').hidden=false;
  document.querySelector('.dialog').classList.toggle('wide',wide);
  setText('dialog-title',title);
  for (const item of ['help-box','login-box','account-box','parts-box'])$(item).hidden=item!==id;
  $('dismiss').focus();
}
function closeDialog(cancel=true){
  if(!$('login-box').hidden&&cancel)send('login_cancel');
  $('secret').value='';
  $('overlay').hidden=true;
  $('shell').inert=false;
  state.loginMode=null;
  state.lastFocus?.focus();
}
$('dismiss').onclick=()=>closeDialog();
$('overlay').onclick=e=>{if(e.target===$('overlay')&&!state.authOnly)closeDialog();};
document.addEventListener('keydown',e=>{
  if(!$('overlay').hidden&&e.key==='Escape'){e.preventDefault();closeDialog();}
  if(e.key==='Tab'&&!$('overlay').hidden){
    const items=all('.dialog button:not(:disabled),.dialog input:not(:disabled)').filter(n=>n.getClientRects().length);
    const a=items[0],b=items[items.length-1];
    if(e.shiftKey&&document.activeElement===a){e.preventDefault();b.focus();}
    else if(!e.shiftKey&&document.activeElement===b){e.preventDefault();a.focus();}
  }
});
$('help').onclick=()=>dialog('help-box','使用帮助',true);
$('pages').onclick=()=>{
  state.draft=new Set(state.selected);
  dialog('parts-box','选择分集',true);
  $('find-page').value='';
  const c=state.preview.catalog;
  $('part-first').max=$('part-last').max=c.entries.length;
  $('part-first').value=state.selected[0]||1;
  $('part-last').value=state.selected.length>1?state.selected[state.selected.length-1]:c.entries.length;
  drawParts();
};
function visibleParts(){
  const needle=$('find-page').value.trim().toLowerCase();
  return state.preview.catalog.entries.filter(e=>(e.page+' '+e.title).toLowerCase().includes(needle));
}
function partSummary(){
  setText('part-count','已选 '+state.draft.size+' / '+state.preview.catalog.entries.length);
  $('apply-pages').disabled=!state.draft.size;
}
function drawParts(){
  const frag=document.createDocumentFragment();
  for(const e of visibleParts()){
    const label=el('label','','part'),box=el('input');
    box.type='checkbox';box.checked=state.draft.has(e.page);box.disabled=e.restricted;
    label.classList.toggle('unavailable',e.restricted);
    box.onchange=()=>{if(box.checked)state.draft.add(e.page);else state.draft.delete(e.page);partSummary();};
    label.append(box,el('small',String(e.page).padStart(2,'0')),el('span',e.title,'grow line-clamp'),
      el('small',e.restricted?'不可下载':e.vip?'会员':e.badge,'badge'),el('small',time(e.duration_ms)));
    frag.append(label);
  }
  if(!frag.childElementCount)frag.append(el('p','没有匹配的分集','no-matches'));
  $('part-list').replaceChildren(frag);
  partSummary();
}
$('find-page').oninput=drawParts;
$('select-range').onclick=()=>{
  const a=Number($('part-first').value),b=Number($('part-last').value);
  const n=state.preview.catalog.entries.length;
  if(!Number.isInteger(a)||!Number.isInteger(b)||a<1||a>b||b>n)return toast('请输入 1 到 '+n+' 之间的连续范围');
  state.draft=new Set(available(a,b));
  $('find-page').value='';
  drawParts();
  $('part-list').children[a-1]?.scrollIntoView({block:'nearest'});
};
$('clear-parts').onclick=()=>{state.draft.clear();drawParts();};
for(const id of ['select-all','invert'])$(id).onclick=()=>{
  for(const e of visibleParts()){
    if(e.restricted)continue;
    if(id==='invert'&&state.draft.has(e.page))state.draft.delete(e.page);
    else state.draft.add(e.page);
  }
  drawParts();
};
$('apply-pages').onclick=()=>{
  state.selected=[...state.draft].sort((a,b)=>a-b);closeDialog();
  refreshSelection();
};

function showLogin(){
  dialog('login-box',state.mcp?'授权 Agent 下载':'登录 B 站');
  const ipv6=$('ipv6').checked;
  document.querySelector('[data-method="browser"]').hidden=ipv6;
  $('remember-row').hidden=state.authOnly;
  $('security').parentElement.hidden=!state.authOnly;
  setText('security',state.mcp?'本次授权允许 Agent 查看收藏并下载，登录凭据保留在本机。':'仅在本机授权。');
  method('qr');
}
function method(mode){
  send('stop_attempt');
  state.loginMode=mode;
  choose('[data-method]','method',mode);
  $('secret').value='';
  $('login-error').hidden=true;
  $('auth-ok').disabled=false;
  for (const m of ['qr','browser','manual'])$(m+'-box').hidden=m!==mode;
  if(mode==='manual')$('secret').focus();
  if(mode==='qr'){
    document.querySelector('canvas').hidden=true;
    $('qr-note').hidden=false;setText('qr-note','正在获取二维码…');
    setText('scan-tip','用哔哩哔哩 App 扫码');
    send('start_qr',{ipv6_only:$('ipv6').checked});
  }
}
function drawCode(grid){
  if(state.loginMode!=='qr')return;
  const c=document.querySelector('canvas'),n=grid.length,cell=7;
  c.width=c.height=(n+8)*cell;
  const pen=c.getContext('2d');
  pen.fillStyle='#fff';pen.fillRect(0,0,c.width,c.height);pen.fillStyle='#111521';
  grid.forEach((row,y)=>row.forEach((bit,x)=>{if(bit)pen.fillRect((x+4)*cell,(y+4)*cell,cell,cell);}));
  c.hidden=false;$('qr-note').hidden=true;
}
$('remember').onchange=()=>send('remember',{enabled:$('remember').checked});
$('account').onclick=()=>state.signed?dialog('account-box','已登录 B 站'):showLogin();
$('signin').onclick=showLogin;
$('logout').onclick=()=>send('logout');
for(const b of all('[data-method]'))b.onclick=()=>method(b.dataset.method);
$('refresh').onclick=()=>method('qr');
$('open-browser').onclick=()=>{$('login-error').hidden=true;send('browser',{ipv6_only:$('ipv6').checked});};
$('auth-ok').onclick=()=>{
  if(!$('secret').value.trim())return toast('请输入 SESSDATA');
  $('auth-ok').disabled=true;
  $('login-error').hidden=true;
  send('manual',{value:$('secret').value.trim(),ipv6_only:$('ipv6').checked});
  $('secret').value='';
};
$('secret').onkeydown=e=>{if(e.key==='Enter')$('auth-ok').click();};
function action(id,name){send('control',{id,action:name});}
function filtered(){
  const q=$('search').value.toLowerCase().trim();
  const finished=state.view==='finished';
  return state.jobs.filter(j=>(j.status==='completed')===finished &&
    [j.progress.title,...j.outcome.saved,...j.outcome.skipped].some(t=>t.toLowerCase().includes(q)));
}
function batchAction(statuses,act){
  for(const job of filtered())if(statuses.includes(job.status))action(job.id,act);
}
$('pause-all').onclick=()=>batchAction(['queued','running'],'pause');
$('resume-all').onclick=()=>batchAction(['paused'],'resume');
$('clear-list').onclick=()=>batchAction(['completed'],'remove');
$('search').oninput=()=>renderJobs();
function jobCard(j) {
  const card=el('article','','card job '+j.status);
  card.dataset.id=j.id;
  const p=j.progress,o=j.outcome,buttons=el('div','','actions');
  const top=el('div','','job-top');
  const title=el('h3',p.title||'任务 '+j.id,'grow');
  title.title=title.textContent;
  top.append(title,el('span',statusLabel[j.status],'status'));
  card.append(top);
  const net=['video','audio'].includes(p.stage),active=['running','stopping'].includes(j.status);
  const info=[{audio:'仅音频',silent:'仅视频',video:'音视频'}[j.mode],p.format,j.ipv6_only?'仅 IPv6':''];
  if(p.count>1)info.push(p.index+' / '+p.count+' 集');
  if(active){
    info.push(stageLabel[p.stage]);
    if(net&&p.done)info.push(bytes(p.done)+(p.total?' / '+bytes(p.total):''));
    if(j.speed_bps&&net){
      info.push(bytes(j.speed_bps)+'/s');
      if(p.total&&p.done<p.total)info.push('约剩 '+time((p.total-p.done)/j.speed_bps*1000));
    }
    if(p.total)info.push((100*p.done/p.total).toFixed(1)+'%');
  }
  if(j.status==='completed'){
    if(o.saved.length)info.push('已保存 '+o.saved.length+' 项');
    if(o.skipped.length)info.push('已校验并跳过 '+o.skipped.length+' 项');
    if(o.extras.length)info.push('附加文件 '+o.extras.length+' 项');
  }
  card.append(el('p',info.filter(Boolean).join('  ·  '),'data'));
  if((active||j.status==='paused')&&p.total){
    const bar=el('progress');bar.max=p.total;bar.value=p.done;
    bar.setAttribute('aria-label',stageLabel[p.stage]||'下载进度');card.append(bar);
  }
  if(j.error)card.append(el('div',j.error,'error'));
  if(o.saved.length||o.skipped.length){
    const files=o.saved.concat(o.skipped);
    const file=el('p',files[0]+(files.length>1?' 等 '+files.length+' 个文件':''),'data note');
    file.title=files.join('\n');card.append(file);
  }
  for(const message of [...new Set(o.warnings)])card.append(el('p',message,'note'));
  function btn(label,cmd,primary=false){
    const b=el('button',label,primary?'primary':'ghost');
    b.dataset.action=typeof cmd==='string'?cmd:label;
    b.onclick=typeof cmd==='function'?cmd:()=>action(j.id,cmd);
    buttons.append(b);
  }
  if(['running','queued'].includes(j.status))btn('暂停','pause');
  if(['running','paused','queued'].includes(j.status))btn('取消','cancel');
  if(j.status==='paused')btn('继续','resume',true);
  if(j.status==='needs_login'&&!state.signed)btn('登录',showLogin,true);
  else if(['cancelled','failed','needs_login'].includes(j.status))btn('重试','retry',true);
  if(['cancelled','failed','needs_login','completed'].includes(j.status))btn('移除记录','remove');
  if(o.saved.length||o.skipped.length)btn('打开目录',()=>send('reveal',{id:j.id}));
  if(buttons.childElementCount)card.append(buttons);
  return card;
}
function renderJobs(){
  const finished=state.view==='finished';
  let jobs=filtered();
  if(finished)jobs.reverse();
  $('pause-all').hidden=$('resume-all').hidden=finished;
  $('clear-list').hidden=!finished;
  $('pause-all').disabled=!jobs.some(j=>['running','queued'].includes(j.status));
  $('resume-all').disabled=!jobs.some(j=>j.status==='paused');
  $('clear-list').disabled=!jobs.length;
  $('empty').hidden=!!jobs.length;
  const query=$('search').value.trim();
  setText('empty-title',query?'没有匹配的记录':finished?'还没有完成的下载':'队列为空');
  const list=$('job-list');
  const old=new Map([...list.children].map(c=>[Number(c.dataset.id),c]));
  const keep=new Set(jobs.map(j=>j.id));
  old.forEach((node,id)=>{if(!keep.has(id))node.remove();});
  jobs.forEach((job,i)=>{
    const key=JSON.stringify(job);
    let current=old.get(job.id);
    if(current?.cacheKey!==key){
      const actionName=current?.contains(document.activeElement)?document.activeElement.dataset.action:null;
      const fresh=jobCard(job);fresh.cacheKey=key;
      if(current)current.replaceWith(fresh);
      else list.insertBefore(fresh,list.children[i]||null);
      current=fresh;
      if(actionName)[...fresh.querySelectorAll('button')].find(b=>b.dataset.action===actionName)?.focus({preventScroll:true});
    }
    if(current!==list.children[i])list.insertBefore(current,list.children[i]||null);
  });
}
function updateJobs(jobs){
  const done=jobs.filter(j=>j.status==='completed').length;
  const wasActive=state.jobs.some(j=>['running','queued','stopping'].includes(j.status));
  state.jobs=jobs;
  for(const [id,n] of [['queue-count',jobs.length-done],['finished-count',done]]){
    $(id).hidden=!n;setText(id,String(n));
  }
  if(state.view==='queue'&&done&&done===jobs.length&&wasActive){
    page('finished');return;
  }
  if(!$('tasks').hidden)renderJobs();
}
let polling=false;
setInterval(()=>{
  if(!state.authOnly&&!polling&&state.jobs.some(j=>['running','queued','stopping'].includes(j.status))){
    polling=true;send('jobs');
  }
},420);
window.receive=(name,data)=>{
  switch(name){
    case 'init':
      state.authOnly=!!data.auth_only;state.mcp=!!data.mcp;
      state.defaultDir=data.default_dir||data.settings.output;
      setAuth(data.signed_in);
      setText('version','BiliSkiff  '+data.version);
      document.body.classList.toggle('auth-only',state.authOnly);
      applySettings(data.settings);
      document.body.classList.remove('loading');
      if(state.authOnly)showLogin();
      else{invalidate();page('create');choose('[data-mode]','mode','video');}
      break;
    case 'settings':
      applySettings(data);
      if(state.preview)refreshSelection(true);
      else if(!state.prepared)invalidate();
      page(state.previous);toast('设置已保存');break;
    case 'pasted':
      $('url').value=data;changed();break;
    case 'library':libraryReply(data);break;
    case 'library_cover':
      if(data.seq===lib.seq)for(const img of all('#library-list img'))if(img.dataset.url===data.url){img.src=data.src;img.hidden=false;}
      break;
    case 'folder':$(state.folderTarget).value=data;break;
    case 'preview':preview(data);break;
    case 'cover':
      if(data.seq===state.seq&&!state.batch){$('poster').src=data.src;$('poster').hidden=false;}
      break;
    case 'added':
      setLoading(false);page('queue');toast('已添加 '+data.length+' 个任务');break;
    case 'jobs':polling=false;updateJobs(data);break;
    case 'qr':drawCode(data);break;
    case 'scanned':setText('scan-tip','请在手机上确认登录');break;
    case 'checking':toast('正在验证本次登录…');break;
    case 'restored':
      setAuth(true);
      if(state.view==='favorites')showFolders();
      else if(state.preview?.needs_login)refreshSelection(true);
      break;
    case 'auth':
      setAuth(data);closeDialog(false);toast(data?'登录成功':'已退出登录');
      if(!data){
        lib.seq++;lib.checked.clear();lib.folders=[];lib.data=null;
        $('library-list').replaceChildren();$('return-results').hidden=true;
        if(state.prepared){$('url').value='';invalidate();}
      }
      if(state.view==='favorites'){showFolders();break;}
      if(state.view==='create'&&!state.prepared&&sources().length&&!isKeyword()){if(state.preview&&state.selected.length)refreshSelection(true);else parse();}
      else if(!state.authOnly)send('jobs');
      break;
    case 'login_error':
      $('auth-ok').disabled=false;
      setText('login-error',data);$('login-error').hidden=false;
      if(state.loginMode==='qr'){document.querySelector('canvas').hidden=true;$('qr-note').hidden=false;setText('qr-note','请刷新二维码');}
      break;
    case 'closing':toast('正在保存进度并关闭…');$('shell').inert=true;break;
    case 'error':setLoading(false);toast(data);break;
  }
};
send('ready');
