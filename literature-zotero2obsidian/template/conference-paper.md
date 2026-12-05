<%*
/* 用法：Templater 新建笔记或在空白笔记插入本模板。书目从 Zotero Desktop 本地 API 读取，需已启用本地 API。
单位、邮箱、通讯身份与中文译名由提示框中的原文核对资料提供；这些不是 Templater 内置变量。参考文献区域保留原文标题、不加中文译名（脚本会自动移除参考文献小节内全角括号（）中的中文翻译片段，英文半角括号原样保留）。
不得把参考文献中的邮箱或来源不明的邮箱填写为作者邮箱。没有证据时保留空邮箱，不加通讯星号。
完整正文由最后一个多行提示框输入。有摘要时，只写一个独立的「## 摘要」，下一行紧接摘要首段，移除段首摘要标签；原文无摘要时省略。摘要不编号，其后各章节连续编号，保留附录原标识。学位论文摘要后直接进入第一章；如有引言，先进入引言再进入第一章，不插入目录等前置内容；不加引文行、页码映射、处理说明和书目备存。图像内文字保持原样，不追加无来源的图内转录或解释。图内真正数据表另转为中文可编辑 Rich Table 副本，并保留完整原图。保留图与题注、表格和公式。仅删除经原文确认的段落编号。标题与数字引文按模板输入提示预排。参考文献区一律为逐条编号列表「1. 2. 3. …」，每条一行编号条目，紧接参考文献标题；禁止使用 [^脚注] 形式罗列参考文献（若原文/旧稿用 [^obsref-N] 之类脚注定义整批参考文献，须改为编号列表）。作者—年份引文只链接原显示文字，如 [Hines (1960)](<#^ref-22>)、（[Hines, 1960](<#^ref-22>)）。同作者多年份分别链接，如（[Emanuel, 2005](<#^ref-1>), [2013](<#^ref-2>)）。作者—年份引文及原刊脚注保留原形式。参考文献可靠匹配时用完整条目信息作为库内链接显示文字，不能只写“库内全文”。引文须链接对应参考条目锚点；citationLinks 只处理待链接的作者—年份引文。
编号引用写「公式3b」，「控制方程」「状态方程」「方程组」按数学含义使用。删除中文与数字、拉丁字母、行内数学之间的多余空格，保留英文词间、数值与拉丁字母单位之间及语法所需空格。含希腊字母的行内数学整体用 $…$，保留上下标、重音和运算关系。
库内出链以完整书目作显示文字。所有Rich Table默认locked:true（禁用图形化编辑），包括已有表及多sheet；主题grid。正文图号、表号保留完整编号，中文标签按排版规范，分别链接对应图片块或完整 Rich Table 的稳定锚点；图块依次为图片、下方题注、图锚，相邻行之间无空行；子图指向包含该面板的完整图，组合编号须逐项核实，跨图/跨表范围不能可靠拆分则保留并报告。排除题注自身、图题注、表内容和参考书目。表题注放入 Rich Table 的 title。表锚顶格独占闭合围栏的下一行，围栏与表锚之间零空行，表锚与后文之间一空行。正文公式引用统一写「公式＋原编号」并链接准确公式块；原编号用数学块内的 \tag{n} 显示在公式右侧，保留原(数字)格式，不在公式下方另写式(n)；数学表达式及既有tag保持原样，锚点仍放在数学环境之外；不把公式本身编号、数学环境、题注或参考文献误当正文引用，组合/范围须逐项核对。人工来源页码的括号形式均核查，原文有意义的页码保留。*/
function richTables(text,parseYaml,stringifyYaml){
 const dump=data=>stringifyYaml(data).trimEnd();
 let blocks=[],tables=[];let s=text.replace(/```[\s\S]*?```|~~~[\s\S]*?~~~/g,b=>{if(/^```rich-table/.test(b)){let x=b.match(/^```rich-table[^\n]*\n([\s\S]*?)```/);const payload=x[1].replace(/^---\r?\n/,'').replace(/\r?\n---\s*$/,'');let data;try{data=JSON.parse(payload);}catch{if(typeof parseYaml!=='function')throw Error('Obsidian parseYaml is required for existing Rich Table YAML');data=parseYaml(payload);}if(!data||typeof data!=='object')throw Error('Invalid Rich Table data');if(data.xlsxSource||data.sheets?.some(sheet=>sheet.xlsxSource))throw Error('外部xlsx表的锁定语义不同，停止并核对，不能声称图形编辑已锁定');if(data.version===3){if(!Array.isArray(data.sheets)||!data.sheets.length)throw Error('Workbook sheets missing');for(const sheet of data.sheets){sheet.locked=true;sheet.theme='grid';}}else if(data.version===2){data.locked=true;data.theme='grid';}else throw Error('Unsupported Rich Table version; preserve and review rather than overwrite');return '```rich-table\n---\n'+dump(data)+'\n---\n```';}return '\u0000BLOCK'+(blocks.push(b)-1)+'\u0000';});
 s=s.replace(/^\|[^\r\n]+\|[ \t]*\r?\n\|[ :|\-]+\|[ \t]*(?:\r?\n\|[^\r\n]+\|[ \t]*)+/gm,raw=>{
  const lines=raw.trimEnd().split(/\r?\n/),split=line=>{let a=[],v='',math=false,code=false;const t=line.trim().slice(1,-1);for(let i=0;i<t.length;i++){const ch=t[i];if(ch==='\\'&&t[i+1]==='|'){v+='\\|';i++;continue;}if(ch==='`')code=!code;if(ch==='$'&&!code&&t[i-1]!=='\\')math=!math;if(ch==='|'&&!math&&!code){a.push(v.trim());v='';}else v+=ch;}a.push(v.trim());return a;};const cells=lines.filter((l,i)=>i!==1).map(split),width=cells[0].length;if(cells.some(r=>r.length!==width))throw Error('Ambiguous Markdown table width');
  const columns=cells[0].map((name,i)=>({id:'c_'+String(i+1).padStart(6,'0'),name}));const data={version:2,columns,rows:cells.slice(1).map((r,i)=>({id:'r_'+String(i+1).padStart(6,'0'),cells:Object.fromEntries(r.map((v,j)=>[columns[j].id,v]))})),theme:'grid',locked:true};
  const block='```rich-table\n---\n'+dump(data)+'\n---\n```';tables.push({raw,block,rows:cells.length-1,columns:width});return block;
 });
 return {text:s.replace(/\u0000BLOCK(\d+)\u0000/g,(_,i)=>blocks[+i]),tables};
}
function findBibliography(body){
 const pattern=/^ {0,3}(`{3,}|~{3,})[^\n]*$|^#{1,6}[ \t]+(?:\d+(?:\.\d+)*[ \t]+)?(?:参考文献|References\b|Bibliography\b)[^\n]*$/gmi;
 let fence=null;
 for(const match of body.matchAll(pattern)){
  const marker=match[1];
  if(marker){
   if(!fence)fence=marker;
   else if(marker[0]===fence[0]&&marker.length>=fence.length&&!match[0].trim().slice(marker.length).trim())fence=null;
  }else if(!fence)return match;
 }
 return null;
}
function prepareBody(body,profile){
 const pagePattern=/[〔【\[（(]\s*(?:(?:源|来源|原文|source)\s*(?:页码|页|pages?)?\s*[:：]?\s*)?(?:p{1,2}\.?\s*\d+(?:\s*[-–—]\s*p?\.?\s*\d+)?|第?\s*\d+(?:\s*[-–—]\s*\d+)?\s*页)\s*[〕】\]）)]/gi;
 const allowed=new Set(profile.originalPageReferences||[]),unreviewed=[...body.matchAll(pagePattern)].map(m=>m[0]).filter(s=>!allowed.has(s));
 if(unreviewed.length)throw Error('核对并移除人为来源页码；原文本身有意义的页码在 originalPageReferences 中准确列出以保留：'+[...new Set(unreviewed)].join('；'));
 const mappings=profile.citationLinks||[];if(!Array.isArray(mappings))throw Error('citationLinks must be an array');
 if(!mappings.length)return body;
 const header=findBibliography(body);if(!header)throw Error('引用映射须对应已核实的参考文献部分');
 let prose=body.slice(0,header.index),references=body.slice(header.index),entries=new Map();
 for(const m of references.matchAll(/^(\d+)\. ([^\n]+)$/gm)){const number=+m[1];if(entries.has(number))throw Error('参考文献编号重复');entries.set(number,m[0]);}
 const protectedSpans=[...prose.matchAll(/```[\s\S]*?```|\$\$[\s\S]*?\$\$|\[\[[^\n]+?\]\]|(?<!!)\[(?:\\.|[^\]\\])+\]\([^\n]*?\)/g)].map(m=>[m.index,m.index+m[0].length]);
 const edits=[],used=new Set();
 for(const mapping of mappings){const {text,reference,occurrence}=mapping;if(typeof text==='string'&&/^\s*(?:\[\s*)?\d+(?:[\s,，;；–—−-]+\d+)*\s*\]?\s*$/.test(text))throw Error('数字引文请在输入稿中完成整组方括号、上标和书目链接');if(typeof text!=='string'||!text||!Number.isInteger(reference)||!entries.has(reference)||!Number.isInteger(occurrence)||occurrence<1)throw Error('引用映射须给出准确 text、reference 和 occurrence，不按相似标题猜配');
  const positions=[];let offset=0;while((offset=prose.indexOf(text,offset))>=0){if(!protectedSpans.some(([a,b])=>offset<b&&offset+text.length>a))positions.push(offset);offset+=text.length;}
  const index=positions[occurrence-1];if(index===undefined)throw Error('引用文字及出现次序不匹配：'+text);
  if(edits.some(e=>index<e.end&&index+text.length>e.start))throw Error('引用映射重叠');
  const label=text.replace(/\\/g,'\\\\').replace(/[\[\]]/g,'\\$&');edits.push({start:index,end:index+text.length,value:'['+label+'](<#^ref-'+reference+'>)'});used.add(reference);
 }
 for(const e of edits.sort((a,b)=>b.start-a.start))prose=prose.slice(0,e.start)+e.value+prose.slice(e.end);
 for(const number of used){const line=entries.get(number),id='ref-'+number,occurrences=[...body.matchAll(new RegExp('\\^'+id+'(?=\\s|$)','g'))];if(occurrences.length&&!line.endsWith(' ^'+id))throw Error('已有同名引用块编号，先核对，不能覆盖：'+id);if(occurrences.length>1)throw Error('引用块编号不唯一');if(!line.endsWith(' ^'+id))references=references.replace(line,line+' ^'+id);}
 return prose+references;
}
function prepareFigureLinks(body,profile){
 const targets=profile.figureTargets||[],mappings=profile.figureLinks||[];
 if(!Array.isArray(targets)||!Array.isArray(mappings))throw Error('figureTargets / figureLinks must be arrays');
 if(!targets.length&&!mappings.length)return body;
 const bibliography=findBibliography(body),proseEnd=bibliography?bibliography.index:body.length;
 const protectedSpans=[...body.slice(0,proseEnd).matchAll(/```[\s\S]*?```|\$\$[\s\S]*?\$\$|\[\[[^\n]+?\]\]|(?<!!)\[(?:\\.|[^\]\\])+\]\([^\n]*?\)|^\|[^\n]+\|[ \t]*\n\|[ :|\-]+\|[ \t]*(?:\n\|[^\n]+\|[ \t]*)+/gm)].map(m=>[m.index,m.index+m[0].length]);
 protectedSpans.push([proseEnd,body.length]);
 const edits=[],numbers=new Map(),ids=new Set();
 for(const target of targets){const {number,image,caption}=target;
  if(typeof number!=='string'||!/^(?:[A-Za-z]\.?)*\d+(?:\.\d+)*$/.test(number)||typeof image!=='string'||!image.startsWith('![')||image.includes('\n')||typeof caption!=='string'||!caption)throw Error('图目标须给出经原文核实的编号、完整图片嵌入行和完整题注');
  if(numbers.has(number)||body.split(image).length!==2||body.split(caption).length!==2)throw Error('图号/图片/题注不唯一，停止核对');
  const id='fig-'+number.toLowerCase().replaceAll('.','-');if(ids.has(id))throw Error('图锚点命名冲突');ids.add(id);
  const start=body.indexOf(image),end=start+image.length,captionStart=body.indexOf(caption),captionEnd=captionStart+caption.length;
  const titleNumber=(caption.replace(/^\*\*/,'').match(/^(?:图|Figure|Fig\.)\s*([A-Za-z]?(?:\.\s*)?\d+(?:\.\d+)*)(?=\s|[.。：:（(、，]|[\u3400-\u9fff]|$)/i)||[])[1]?.replace(/\s/g,'');
  if(titleNumber!==number||start>=proseEnd||captionStart<end||captionEnd>proseEnd)throw Error('图号与真实题注/位置不一致');
   const gap=body.slice(end,captionStart),anchor='^'+id;
   const existing=[...body.matchAll(new RegExp('^\\^'+id+'[ \\t]*$','gm'))];
   const gapLines=gap.split('\n').map(line=>line.trim()).filter(Boolean);
   const afterCaption=existing[0]?.index===captionEnd+1&&body[captionEnd]==='\n';
   const between=existing.length===1&&existing[0].index>=end&&existing[0].index<captionStart&&gapLines.length===1&&gapLines[0]===anchor;
   if(existing.length>1||(existing.length&&!afterCaption&&!between))throw Error('图块锚点冲突');
   if(!gap.includes('\n')||(gapLines.length&&!between))throw Error('题注须位于图片下一行');
   if(gap!=='  \n')edits.push({start:end,end:captionStart,value:'  \n'});
   if(!afterCaption)edits.push({start:captionEnd,end:captionEnd,value:'\n'+anchor});
  protectedSpans.push([start,captionEnd]);numbers.set(number,{id,image,caption});
 }
 for(const mapping of mappings){const {text,number,occurrence,context}=mapping,target=numbers.get(number);
  if(!target||typeof text!=='string'||!text||!Number.isInteger(occurrence)||occurrence<1)throw Error('正文图引用须提供原显示文字、已核实图号和出现次序');
  if(new Set(text.match(/\d+(?:\.\d+)*/g)||[]).size>1)throw Error('跨图组合/范围不得伪配单个图目标；按原文逐个显式编号链接，无法可靠拆分则保留并报告');
  let low=0,high=proseEnd;
  if(context!==undefined){if(typeof context!=='string'||!context||body.split(context).length!==2)throw Error('组合图号的原文上下文须准确且唯一');low=body.indexOf(context);high=low+context.length;}
  const positions=[];let offset=low;
  while((offset=body.indexOf(text,offset))>=0&&offset+text.length<=high){if(!protectedSpans.some(([a,b])=>offset<b&&offset+text.length>a))positions.push(offset);offset+=text.length;}
  const index=positions[occurrence-1];if(index===undefined)throw Error('图引用不存在，或位于题注、图片、已有链接、代码/表格或参考文献内');
  if(edits.some(e=>index<e.end&&index+text.length>e.start))throw Error('图引用映射重叠');
  const label=text.replace(/\\/g,'\\\\').replace(/[\[\]]/g,'\\$&');edits.push({start:index,end:index+text.length,value:'['+label+'](<#^'+target.id+'>)'});
 }
 for(const edit of edits.sort((a,b)=>b.start-a.start))body=body.slice(0,edit.start)+edit.value+body.slice(edit.end);
 return body;
}
function prepareTableLinks(body,profile,parseYaml){
 const targets=profile.tableTargets||[],mappings=profile.tableLinks||[],excluded=profile.tableExcludedContexts||[];
 if(!Array.isArray(targets)||!Array.isArray(mappings)||!Array.isArray(excluded))throw Error('tableTargets / tableLinks / tableExcludedContexts must be arrays');
 const bibliography=findBibliography(body),proseEnd=bibliography?bibliography.index:body.length;
 const protectedSpans=[...body.slice(0,proseEnd).matchAll(/```[\s\S]*?```|\$\$[\s\S]*?\$\$|\[\[[^\n]+?\]\]|(?<!!)\[(?:\\.|[^\]\\])+\]\([^\n]*?\)|^\|[^\n]+\|[ \t]*\n\|[ :|\-]+\|[ \t]*(?:\n\|[^\n]+\|[ \t]*)+/gm)].map(m=>[m.index,m.index+m[0].length]);
 protectedSpans.push([proseEnd,body.length]);
 for(const text of excluded){if(typeof text!=='string'||!text||body.split(text).length!==2)throw Error('排除的表注/非正文段须准确且唯一');const start=body.indexOf(text);protectedSpans.push([start,start+text.length]);}
 for(const target of profile.figureTargets||[]){const start=body.indexOf(target.caption);if(start>=0)protectedSpans.push([start,start+target.caption.length]);}
 for(const m of body.slice(0,proseEnd).matchAll(/^!\[[^\n]+\n(?:\^[^\n]+\n)?\n(?:\*\*)?(?:图|Figure|Fig\.)[^\n]+/gm))protectedSpans.push([m.index,m.index+m[0].length]);
  const edits=[],numbers=new Map(),registered=new Set(),anchorIds=new Set();
  const fences=/^ {0,3}(`{3,}|~{3,})([^\n]*)\n([\s\S]*?)^ {0,3}\1[ \t]*(?=\n|$)/gm;
  const definitions=[...body.replace(fences,'').matchAll(/(?:^|[ \t])\^(tbl-[A-Za-z0-9-]+)[ \t]*(?=\n|$)/gm)].map(m=>m[1]);
  const tables=[...body.slice(0,proseEnd).matchAll(fences)]
   .filter(m=>m[1]==='```'&&m[2].trim()==='rich-table')
   .map(m=>({start:m.index,end:m.index+m[0].length,raw:m[0],data:parseYaml(m[3].replace(/^---\n/,'').replace(/\n---\s*$/,'').trim())}));
  const tableLabel=caption=>typeof caption==='string'?caption.replace(/^\*\*/,'').match(/^(?:表|Table)\s*([A-Za-z]?\d+(?:\.\d+)*(?:\([a-z]\)|[a-z])?)(?=\s|[.。：:（(、，]|[\u3400-\u9fff]|$)/i)?.[1]:undefined;
  const idFor=number=>'tbl-'+number.toLowerCase().replaceAll('.','-').replace(/[()]/g,'');
  const escapeRegExp=value=>value.replace(/[.*+?^${}()|[\]\\]/g,'\\$&');
  for(const table of tables){
   const after=body.slice(table.end).match(/^(?:\n[ \t]*)+\^(tbl-[A-Za-z0-9-]+)[ \t]*(?=\n|$)/);
   if(after){table.anchor=after[1];table.anchorEnd=table.end+after[0].length;}
   protectedSpans.push([table.start,table.anchorEnd??table.end]);
  }
  const inferredTargets=tables.flatMap(table=>{
   const preceding=body.slice(0,table.start).match(/^(?<caption>(?:\*\*)?(?:表|Table)\s*[A-Za-z]?\d[^\n]*?)[ \t]+\^tbl-[A-Za-z0-9-]+[ \t]*\n(?:[ \t]*\n)*(?![\s\S])/im);
   const caption=preceding?.groups.caption;
   const number=tableLabel(caption);
   return number&&!targets.some(target=>target.number===number)?[{number,caption}]:[];
  });
  for(const {number,caption} of [...targets,...inferredTargets]){
   if(typeof number!=='string'||typeof caption!=='string'||caption.includes('\n')||tableLabel(caption)!==number||numbers.has(number))throw Error('表目标须给出经原文核实的唯一编号与完整题注');
   const captionLine=new RegExp('^'+escapeRegExp(caption)+'(?:[ \\t]+\\^(tbl-[A-Za-z0-9-]+))?[ \\t]*\\n(?:[ \\t]*\\n)*$','m');
   const options=tables.map(table=>{
    const prefix=body.slice(0,table.start);
    const preceding=[...prefix.matchAll(new RegExp(captionLine.source,'gm'))].find(m=>m.index+m[0].length===prefix.length);
    return {table,preceding};
   }).filter(({table,preceding})=>table.data?.title===caption||preceding);
   if(options.length!==1||registered.has(options[0].table))throw Error('表题注须与唯一的 Rich Table 对应：'+number);
   const {table,preceding}=options[0];
   registered.add(table);
   const inferredId=idFor(number);
   if(preceding&&table.data?.title&&table.data.title!==caption)throw Error('块内外题注冲突：'+number);
   if(table.anchor&&preceding?.[1])throw Error('表块锚点重复：'+number);
   table.legacyAnchor=preceding?.[1];
   table.id=table.anchor||table.legacyAnchor||inferredId;
   numbers.set(number,table.id);
   if(preceding){
    protectedSpans.push([preceding.index,table.start]);
    edits.push({start:preceding.index,end:table.start,value:''});
   }
   if(!table.data.title){
    const labelPrefix=new RegExp('^(?:\\*\\*)?(?:表|Table)\\s*'+escapeRegExp(number)+'[.：:]?(?:\\*\\*)?\\s*','i');
    const formatted='**表'+number+'：** '+caption.replace(labelPrefix,'');
    edits.push({start:table.start,end:table.end,value:table.raw.replace(/^---\n/m,mark=>mark+'title: '+JSON.stringify(formatted)+'\n')});
   }
  }
  for(const table of tables){
   const label=tableLabel(table.data?.title);
   const id=table.id||table.anchor||(label&&idFor(label));
   if(!id)continue;
   const expectedDefinitions=table.anchor||table.legacyAnchor?1:0;
   if(anchorIds.has(id)||definitions.filter(key=>key===id).length!==expectedDefinitions)throw Error('表块锚点重复或位置不明：'+id);
   anchorIds.add(id);
   const end=table.anchorEnd??table.end;
   const following=body.slice(end).match(/^\n(?:[ \t]*\n)*/)?.[0]??'';
   const spacing=end+following.length<body.length?'\n\n':'';
   edits.push({start:table.end,end:end+following.length,value:'\n^'+id+spacing});
  }
 for(const mapping of mappings){const {text,number,occurrence,context}=mapping,id=numbers.get(number);
  if(!id||typeof text!=='string'||!text||!Number.isInteger(occurrence)||occurrence<1)throw Error('正文表引用须提供原显示文字、已核实表号和出现次序');
  if(new Set(text.match(/\d+(?:\.\d+)*/g)||[]).size>1)throw Error('跨表组合/范围不得伪配单个表目标；逐个显式编号链接，不可靠时保留并报告');
  let low=0,high=proseEnd;if(context!==undefined){if(typeof context!=='string'||!context||body.split(context).length!==2)throw Error('组合表号的原文上下文须准确且唯一');low=body.indexOf(context);high=low+context.length;}
  const positions=[];let offset=low;while((offset=body.indexOf(text,offset))>=0&&offset+text.length<=high){if(!protectedSpans.some(([a,b])=>offset<b&&offset+text.length>a))positions.push(offset);offset+=text.length;}
  const index=positions[occurrence-1];if(index===undefined)throw Error('表引用不存在，或位于题注、表内容、图题注、已有链接、参考文献/排除段内');
  if(edits.some(e=>index<e.end&&index+text.length>e.start))throw Error('表引用映射重叠');
  const label=text.replace(/\\/g,'\\\\').replace(/[\[\]]/g,'\\$&');edits.push({start:index,end:index+text.length,value:'['+label+'](<#^'+id+'>)'});
 }
 for(const edit of edits.sort((a,b)=>b.start-a.start))body=body.slice(0,edit.start)+edit.value+body.slice(edit.end);
 return body;
}
function prepareEquationLinks(body,profile){
 const targets=profile.equationTargets||[],mappings=profile.equationLinks||[],excluded=profile.equationExcludedContexts||[];
 if(!Array.isArray(targets)||!Array.isArray(mappings)||!Array.isArray(excluded))throw Error('equationTargets / equationLinks / equationExcludedContexts must be arrays');
 if(!targets.length&&!mappings.length)return body;
 const bibliography=findBibliography(body),proseEnd=bibliography?bibliography.index:body.length;
 const codeSpans=[...body.matchAll(/```[\s\S]*?```/g)].map(m=>[m.index,m.index+m[0].length]);
 const mathBlocks=[...body.matchAll(/^\$\$[^\S\n]*\n[\s\S]*?\n\$\$[^\S\n]*$|^\$\$[^\n]+\$\$[^\S\n]*$/gm)].filter(m=>!codeSpans.some(([a,b])=>m.index<b&&m.index+m[0].length>a));
 const protectedSpans=[...codeSpans,...mathBlocks.map(m=>[m.index,m.index+m[0].length]),[proseEnd,body.length],...[...body.slice(0,proseEnd).matchAll(/\[\[[^\n]+?\]\]|(?<!!)\[(?:\\.|[^\]\\])+\]\([^\n]*?\)|^\|[^\n]+\|[ \t]*\n\|[ :|\-]+\|[ \t]*(?:\n\|[^\n]+\|[ \t]*)+/gm)].map(m=>[m.index,m.index+m[0].length])];
 for(const text of excluded){if(typeof text!=='string'||!text||body.split(text).length!==2)throw Error('排除的非正文公式说明须准确且唯一');const start=body.indexOf(text);protectedSpans.push([start,start+text.length]);}
 for(const target of [...(profile.figureTargets||[]),...(profile.tableTargets||[])]){if(typeof target.caption==='string'){const start=body.indexOf(target.caption);if(start>=0)protectedSpans.push([start,start+target.caption.length]);}}
 for(const m of body.slice(0,proseEnd).matchAll(/^!\[[^\n]+\n(?:\^[^\n]+\n)?\n(?:\*\*)?(?:图|Figure|Fig\.)[^\n]+/gm))protectedSpans.push([m.index,m.index+m[0].length]);
 const edits=[],numbers=new Map(),ids=new Set(),assignedMath=new Set();
 for(const target of targets){const {number,label,math}=target;
  if(typeof number!=='string'||!/^(?:[A-Za-z]\.?)*\d+(?:\.\d+)*$/.test(number)||numbers.has(number))throw Error('公式目标编号须已核实且唯一');
  const id='eq-'+number.toLowerCase().replaceAll('.','-');if(ids.has(id))throw Error('公式锚点命名冲突');ids.add(id);
  let block,labelStart,labelEnd;
  if(label!==undefined){if(typeof label!=='string'||!label||label.includes('\n'))throw Error('公式编号须为准确独立行');let pos=0,positions=[];for(const line of body.split('\n')){if(line===label)positions.push(pos);pos+=line.length+1;}if(positions.length!==1)throw Error('公式编号行不唯一');labelStart=positions[0];labelEnd=labelStart+label.length;
   const parsed=(label.match(/^(?:式|公式|Eq\.?|Equation)?\s*[（(]?\s*([A-Za-z]?(?:\.\s*)?\d+(?:\.\d+)*)\s*[）)]?$/i)||[])[1]?.replace(/\s/g,'');if(parsed!==number)throw Error('公式编号行与目标号不一致');
   const candidates=mathBlocks.filter(m=>m.index+m[0].length<labelStart&&!body.slice(m.index+m[0].length,labelStart).replace('^'+id,'').trim());if(candidates.length!==1)throw Error('公式编号前没有唯一相邻数学块');block=candidates[0];protectedSpans.push([labelStart,labelEnd]);
  }else{if(typeof math!=='string'||!math)throw Error('须提供原独立编号label，或含原编号tag的完整math');const candidates=mathBlocks.filter(m=>m[0]===math);if(candidates.length!==1)throw Error('原公式数学块不唯一');block=candidates[0];const tag=(math.match(/\\tag\*?\{([^}]+)\}/)||[])[1];if(tag!==number)throw Error('不得为原文未编号公式臆造编号');}
  if(block.index>=proseEnd||assignedMath.has(block.index)||(math!==undefined&&math!==block[0]))throw Error('公式位置/内容不一致或同一公式被重复编号');assignedMath.add(block.index);
  const end=block.index+block[0].length,existing=[...body.matchAll(new RegExp('\\^'+id+'(?=\\s|$)','g'))];if(existing.length>1||(existing.length&&!body.slice(end).startsWith('\n^'+id+'\n')))throw Error('公式块锚点冲突');
  if(!existing.length)edits.push({start:end,end,value:'\n^'+id});numbers.set(number,id);
 }
 for(const mapping of mappings){const {text,number,occurrence,context}=mapping,id=numbers.get(number);
  if(!id||typeof text!=='string'||!text||!Number.isInteger(occurrence)||occurrence<1)throw Error('正文公式引用须提供原显示文字、已核实目标号和出现次序');
  if(new Set(text.match(/\d+(?:\.\d+)*/g)||[]).size>1)throw Error('公式组合/范围不能伪配单个目标；逐项核实，不可靠时保留并报告');
  let low=0,high=proseEnd;if(context!==undefined){if(typeof context!=='string'||!context||body.split(context).length!==2)throw Error('组合公式引用的原段须准确且唯一');low=body.indexOf(context);high=low+context.length;}
  const positions=[];let offset=low;while((offset=body.indexOf(text,offset))>=0&&offset+text.length<=high){if(!protectedSpans.some(([a,b])=>offset<b&&offset+text.length>a))positions.push(offset);offset+=text.length;}
  const index=positions[occurrence-1];if(index===undefined)throw Error('引用不存在，或匹配到公式本身编号、数学环境、已有链接、题注、表内容或参考文献');if(edits.some(e=>index<e.end&&index+text.length>e.start))throw Error('公式引用映射重叠');
  const escaped=text.replace(/\\/g,'\\\\').replace(/[\[\]]/g,'\\$&');edits.push({start:index,end:index+text.length,value:'['+escaped+'](<#^'+id+'>)'});
 }
 for(const edit of edits.sort((a,b)=>b.start-a.start))body=body.slice(0,edit.start)+edit.value+body.slice(edit.end);
 return body;
}
function formatEquationNumbering(body){
 const references=findBibliography(body),proseEnd=references?references.index:body.length;
 const codeSpans=[...body.matchAll(/```[\s\S]*?```/g)].map(m=>[m.index,m.index+m[0].length]);
 const blocks=[...body.matchAll(/^\$\$[^\S\n]*\n[\s\S]*?\n\$\$[^\S\n]*$|^\$\$[^\n]+\$\$[^\S\n]*$/gm)].filter(m=>m.index<proseEnd&&!codeSpans.some(([a,b])=>m.index<b&&m.index+m[0].length>a));
 const edits=[],numbers=new Set();let index=0;
 for(const line of body.split('\n')){
  const start=index,end=start+line.length;index=end+1;
  if(start>=proseEnd||codeSpans.some(([a,b])=>start>=a&&start<b)||blocks.some(m=>start>=m.index&&start<m.index+m[0].length))continue;
  const match=line.match(/^(?:(?:式|公式|Eq\.?|Equation)\s*)?[（(]\s*([A-Za-z]?(?:\.\s*)?\d+(?:\.\d+)*)\s*[）)]$/i);if(!match)continue;
  const number=match[1].replace(/\s/g,'');if(numbers.has(number))throw Error('独立公式编号重复，先核对原文');numbers.add(number);
  const adjacent=blocks.filter(m=>{const mathEnd=m.index+m[0].length;if(mathEnd>=start)return false;return /^\s*(?:\^eq-[a-z0-9-]+\s*)?$/.test(body.slice(mathEnd,start));});
  if(adjacent.length!==1)throw Error('独立公式编号未与唯一数学块相邻，停止而不猜配');
  const block=adjacent[0],tags=[...block[0].matchAll(/\\tag\*?\{([^}]+)\}/g)];if(tags.length>1||(tags.length===1&&tags[0][1]!==number))throw Error('已有公式tag与外部编号不一致，停止核对');
  if(!tags.length){const close=block.index+block[0].lastIndexOf('$$');let insertion=close;
   // Add only numbering metadata, outside any matrix/aligned sub-environment and before the display delimiter.
   if(body[insertion-1]==='\n')edits.push({start:insertion,end:insertion,value:'\\tag{'+number+'}\n'});
   else edits.push({start:insertion,end:insertion,value:'\\tag{'+number+'}'});
  }
  let removeEnd=end;if(body.slice(end,end+2)==='\n\n')removeEnd+=2;else if(body[end]==='\n')removeEnd++;
  edits.push({start,end:removeEnd,value:''});
 }
 for(const edit of edits.sort((a,b)=>b.start-a.start))body=body.slice(0,edit.start)+edit.value+body.slice(edit.end);
 return body;
}
function stripReferenceTranslations(body){
 // 参考文献区域不保留中文译名：仅移除参考文献小节内全角括号（…）中夹带中文的翻译片段，英文半角括号（如 (FVCOM)、(Eds.)）原样保留。
 const header=findBibliography(body);
 if(!header)return body;
 const head=body.slice(0,header.index),tail=body.slice(header.index);
 const cleaned=tail.replace(/（[^（）]*[\u3400-\u9fff][^（）]*）/g,'');
 return head+cleaned;
}
function validateAbstract(body,isThesis,sourceMode){
 const lines=body.split(/\r?\n/),headings=[],sections=[];
 const abstractName=/(?:[中英]文)?摘要|Abstract/i;
 const abstractTitle=new RegExp('^(?:'+abstractName.source+')(?:[ \\t]*[:：].*|[ \\t]*)$','i');
 const inlineLabel=new RegExp('^ {0,3}(?:\\*\\*|__)?(?:'+abstractName.source+')[ \\t]*(?:\\*\\*|__)?[ \\t]*(?:[:：]|$)','i');
 let fence;
 const visible=lines.map((line,i)=>{
  const marker=line.match(/^ {0,3}(`{3,}|~{3,})(.*)$/);
  if(fence){
   if(marker&&marker[1][0]===fence[0]&&marker[1].length>=fence.length&&!marker[2].trim())fence=null;
   return '';
  }
  if(marker){fence=marker[1];return '';}
  const heading=line.match(/^ {0,3}(#{1,6})[ \t]+(.+?)\s*$/);
  if(heading){
   const level=heading[1].length;
   if(level===1)throw Error('正文从 H2 开始，题名由模板生成');
   const rawTitle=heading[2].replace(/[ \t]+#+$/,'');
   if(abstractTitle.test(rawTitle.replace(/\*\*|__/g,''))){
    headings.push({line:i,level,title:rawTitle,isAbstract:true});
    return line;
   }
   const depth=level-2;
   if(depth>sections.length)throw Error('第 '+(i+1)+' 行章节缺少直接上级');
   sections[depth]=(sections[depth]||0)+1;
   sections.length=depth+1;
   const prefix=sections.join('.')+' ';
   if(!heading[2].startsWith(prefix))throw Error('第 '+(i+1)+' 行章节应使用编号 '+prefix.trim());
   const title=heading[2].slice(prefix.length).replace(/[ \t]+#+$/,'');
   headings.push({line:i,level,title,isAbstract:abstractTitle.test(title.replace(/\*\*|__/g,''))});
  }
  return line;
 });
 const abstracts=headings.filter(h=>h.isAbstract);
 if(abstracts.length>1)throw Error('仅保留一份摘要；核对独有内容后再输入');
 const abstract=abstracts[0],next=headings[abstract?1:0];
 const abstractArea=visible.slice(0,(next?.line??visible.length));
 if(abstractArea.some(line=>inlineLabel.test(line)))throw Error('请移除段首摘要标签，并用独立的 ## 摘要 作标题');
 if(!abstract)return;
 if((!sourceMode&&abstract.title!=='摘要')||abstract.level!==2||/^\d+(?:\.\d+)*[ \t]+/.test(abstract.title)||abstract!==headings[0]||lines.slice(0,abstract.line).some(line=>line.trim()&&!/^ {0,3}>/.test(line)))throw Error('请在题头和正文之间用无编号的 H2 写摘要标题');
 if(!visible[abstract.line+1]?.trim()||next?.line===abstract.line+1)throw Error('摘要首段须紧接标题下一行');
 if(next?.level!==2||!/^ {0,3}##[ \t]+1[ \t]+\S/.test(lines[next.line]))throw Error('摘要后须直接进入以 1 编号的正文 H2');
 if(isThesis){
  const mainHeadings=headings.filter(h=>h.level===2);
  const hasIntroduction=/^引言(?:$|[\s：:])/.test(next.title);
  const chapter=mainHeadings[hasIntroduction?2:1]?.title||'';
  if(!/^第(?:一|1)章/.test(chapter))throw Error('学位论文摘要后应直接进入第一章；如原文有引言，先保留引言再进入第一章，不插入目录等前置内容');
 }
}
function validateSourceAdditions(body){
 // Only generated transcription labels are guarded here; source fidelity is
 // checked against the original document, not inferred from a keyword match.
 const label=/^(?:#{1,6}[ \t]+)?(?:\d+(?:\.\d+)*[ \t]+)?(?:[-+*][ \t]+)?(?:\*\*|__)?(?:图内标注|图内节点依次为|图内文字(?:转录|翻译|解释)?|图内翻译)(?:\*\*|__)?[ \t]*(?:[:：]|$)/;
 let fence;
 for(const line of body.split(/\r?\n/)){
  const marker=line.match(/^ {0,3}(`{3,}|~{3,})(.*)$/);
  if(fence){
   if(marker&&marker[1][0]===fence[0]&&marker[1].length>=fence.length&&!marker[2].trim())fence=null;
   continue;
  }
  if(marker){fence=marker[1];continue;}
  if(/^(?: {4}|\t)/.test(line))continue;
  const visible=line.replace(/^ {0,3}(?:>[ \t]*)?/,'');
  if(label.test(visible))throw Error('请移除额外的图内转录或解释标记；图内数据表应作为有来源的 Rich Table 副本');
 }
}
function render(d,profile,body,key){
 body=stripReferenceTranslations(body);
 const labels={journalArticle:'期刊论文',thesis:'学位论文',conferencePaper:'会议论文',preprint:'预印本'},type=labels[d.itemType];if(!type)throw Error('Unsupported actual Zotero type');
 const year=Number(String(d.date).match(/(?:18|19|20)\d{2}/)?.[0]);if(!year)throw Error('Missing verified publication year');
 if(!profile.authors?.length||!profile.affiliations?.length)throw Error('Authors and affiliations required');
 const sourceMode=profile.publicationRole==='source_note';
 const sourceLabels={journalArticle:'Journal Article',thesis:'Thesis',conferencePaper:'Conference Paper',preprint:'Preprint'};
 const yaml=sourceMode?['---','type: '+JSON.stringify(sourceLabels[d.itemType]),'year: '+year,'keywords: '+JSON.stringify(profile.keywords||[])]:['---','类型: '+JSON.stringify(type),'年份: '+year,'关键词: '+JSON.stringify(profile.keywords||[])];if(d.itemType==='journalArticle')yaml.push((sourceMode?'journal: ':'期刊名: ')+JSON.stringify(d.publicationTitle||''));yaml.push('---','');
 const title=profile.originalTitle||d.title;let head='# '+title+'\n';if(!sourceMode&&!/[\u3400-\u9fff]/.test(title)){if(!profile.titleZh)throw Error('Translated title required');head+=profile.titleZh+'\n';}head+='\n';
 const superscript=marks=>marks.length?'${}^{'+marks.join(',')+'}$':'';
 const escapeName=name=>name.replace(/[\\*_#\[\]|~=$^<>]/g,'\\$&');
 head+=profile.authors.map(a=>{const label=escapeName(a.name);const name=a.email?'['+label+'](mailto:'+a.email+')':label;const marks=[...(a.units||[]),...(a.corresponding?['\\ast']:[])];return name+superscript(marks);}).join('; ')+'\n\n';
 head+=profile.affiliations.map(a=>{const marker=superscript(a.id==null||a.id===''?[]:[a.id]);return (marker?marker+' ':'')+escapeName(a.name);}).join('  \n')+'\n\n';
 validateAbstract(body,d.itemType==='thesis'&&!sourceMode,sourceMode);
 validateSourceAdditions(body);
 if(/原有书目属性备存/.test(body))throw Error('请先清理原有书目属性备存');
 if(/\|库内全文\]\]/.test(body))throw Error('库内链接应以完整参考文献条目信息为显示文字');
 if(/\[\^obsay-\d+\]/.test(body))throw Error('作者—年份引用保留原样，不附加生成的上标脚注');
 const prepared=prepareFigureLinks(prepareBody(body.replace(/\r\n/g,'\n'),profile),profile);
  const converted=richTables(prepared,tp.obsidian.parseYaml,tp.obsidian.stringifyYaml);
  const withTableLinks=prepareTableLinks(converted.text,profile,tp.obsidian.parseYaml);
  converted.text=formatEquationNumbering(prepareEquationLinks(withTableLinks,profile));if(/^\|[\s:|-]+\|\s*$/m.test(converted.text.replace(/```[\s\S]*?```/g,'')))throw Error('表格只能用 Rich Table 数据块，禁止 Markdown 管道表');return {text:yaml.join('\n')+'\n'+head+converted.text.trimEnd()+'\n\n---\n\n## [Zotero Item](zotero://select/library/items/'+key+')\n',tables:converted.tables};
}
function safeFilename(year,authors,title){let author=authors.length===1?authors[0]:authors.length===2?authors.join(' and '):authors[0]+' et al';const clean=s=>s.replace(/[<>:"/\\|?*]/g,c=>({'/':'／',':':'：','?':'？','*':'＊','"':'＂','<':'＜','>':'＞','\\':'＼','|':'｜'}[c])).replace(/[ .]+$/,'');let prefix=clean(year+'-'+author+'-'),tail='';for(const ch of clean(title)){if(prefix.length+tail.length+ch.length+3>250)break;tail+=ch;}return prefix+tail.replace(/[ .]+$/,'');}
const expectedType="conferencePaper";
const current=tp.file.content||'';
if(current.trim()&&!current.includes('const expectedType='))throw new Error('请在空白笔记使用模板；已有文献先备份并单独排版，避免重复正文。');
const key=(await tp.system.prompt('Zotero 条目 key（8 位），本地 API 只读获取书目', '', true)).trim();
if(!/^[A-Z0-9]{8}$/.test(key))throw new Error('Zotero key 格式错误');
// Desktop direct loopback client: no browser proxy, credentials or security-setting changes.
const desktopHttp=window.require('http');
const item=await new Promise((resolve,reject)=>{const req=desktopHttp.get({hostname:'127.0.0.1',port:23119,path:'/api/users/0/items/'+key,headers:{'Zotero-API-Version':'3',Accept:'application/json'}},res=>{let raw='';res.setEncoding('utf8');res.on('data',chunk=>raw+=chunk);res.on('end',()=>{if(res.statusCode!==200)return reject(new Error('Zotero API HTTP '+res.statusCode));try{resolve(JSON.parse(raw));}catch(error){reject(error);}});});req.on('error',reject);req.setTimeout(8000,()=>req.destroy(new Error('Zotero local API timeout')));});
const d=item.data;
if(d.itemType!==expectedType)throw new Error('Zotero 实际类型为 '+d.itemType+'，不能套用当前类型模板');
const authorRows=(d.creators||[]).filter(a=>a.creatorType==='author');
const names=authorRows.map(a=>a.name||[a.firstName,a.lastName].filter(Boolean).join(' '));
const filename=safeFilename(String(d.date).match(/(?:18|19|20)\d{2}/)?.[0]||'',authorRows.map(a=>a.lastName||a.name),d.title);
const target=tp.config.target_file;
// Only the explicitly isolated temporary test folder may generate a duplicate preview.
const isolatedTest=target?.parent?.path==='文献/template/临时运行测试';
const existing=tp.app.vault.getMarkdownFiles().filter(f=>f.path!==target?.path&&f.basename.toLowerCase()===filename.toLowerCase());
if(existing.length&&!isolatedTest)throw new Error('同一文件名已存在：'+existing.map(f=>f.path).join('；')+'。请使用既有文献，不创建重复条目。');
let outputFilename=filename;
if(isolatedTest){const chars=Array.from(filename),suffix='（临时测试）';while(chars.join('').length+suffix.length+3>250)chars.pop();outputFilename=chars.join('')+suffix;if(tp.app.vault.getAbstractFileByPath(target.parent.path+'/'+outputFilename+'.md'))throw new Error('临时输出已存在，先核查，不覆盖。');}
const initial={publicationRole:'translated_note',originalTitle:d.title,titleZh:((d.extra||'').match(/(?:^|\n)titleTranslation:\s*([^\n]+)/)||[])[1]||'',keywords:(d.tags||[]).map(t=>t.tag),authors:names.map(name=>({name,email:'',units:[],corresponding:false})),affiliations:[{id:'1',name:''}],citationLinks:[],figureTargets:[],figureLinks:[],tableTargets:[],tableLinks:[],tableExcludedContexts:[],equationTargets:[],equationLinks:[],equationExcludedContexts:[],originalPageReferences:[]};
const json=await tp.system.prompt('按原 PDF 核对作者、单位编号、邮箱、通讯身份；作者与单位名称照录原文，不翻译；无来源的邮箱/星号留空。保留完整作者姓名。citationLinks按原PDF内链或唯一书目信息核实，填写原引用text、参考编号reference和出现次序occurrence（从1开始）；未确定不猜配。原文有意义的页码可在originalPageReferences准确列出。figureTargets逐图填number、完整图片嵌入行image和完整题注caption；figureLinks填原文text、number、occurrence及可选唯一context。tableTargets填number和完整caption（Rich Table 的 title，或紧邻表格的旧题注）；tableLinks同样填text、number、occurrence、可选context，非正文表注在tableExcludedContexts准确列出。目标及映射按原文核实。数字引文在输入稿中提前完成整组方括号、上标与链接，覆盖题注、脚注文字和表格。citationLinks 只填尚未链接的作者—年份引文。公式引用填写equationTargets(number、含原文tag的完整math；旧独立编号label仅用于导入核对，输出自动归入数学块)及equationLinks(text、number、occurrence、可选唯一context)；非正文公式说明可在equationExcludedContexts列出，未编号公式不造号。',JSON.stringify(initial,null,2),true,true);
const profile=JSON.parse(json);
if(profile.authors.length!==authorRows.length||profile.authors.some(a=>!a.name)||profile.affiliations.some(a=>!a.name))throw new Error('作者人数或单位未完成核对');
if(profile.authors.some(a=>a.email&&!/^[^\s@]+@[^\s@]+\.[^\s@]+$/.test(a.email)))throw new Error('邮箱格式错误');
const body=await tp.system.prompt('粘贴唯一版本完整正文：有摘要时，开头单独一行写「## 摘要」，首段紧接下一行，移除段首摘要标签；原文无摘要时省略。学位论文摘要后直接进入第一章；如有引言，先进入引言再进入第一章，不插入目录等前置内容；保留图、题注和公式；不追加无来源的图内转录或解释，不加页码映射及备存；图内真正数据表另转为中文可编辑 Rich Table 副本，原图保持完整；参考文献保留原文标题、不加中文译名；参考文献区须为逐条编号列表（1. 2. 3. …），每条一行，紧接标题，不用 [^脚注] 罗列；摘要不编号，其后各章节连续分级编号，包含附录、声明和补材（1、1.1、1.1.1），含主文「## N 参考文献」和补充材料内「### M.K 参考文献」，N、M.K 用实际节序号。每组数字引文统一用一对可见的 ASCII 方括号 []，方括号和引文一起置于 <sup> 内。原刊无括号时补齐，已有括号时统一为一对方括号。连续范围用 ASCII -，保留编号和其他分隔符，各显式编号链接对应书目。作者—年份引文和原刊脚注保留原形式。编号引用写「公式3b」，「控制方程」「状态方程」「方程组」按数学含义使用。删除中文与数字、拉丁字母、行内数学之间的多余空格，保留英文词间、数值与拉丁字母单位之间及语法所需空格。含希腊字母的行内数学整体用 $…$，保留上下标、重音和运算关系。正文图号、表号、公式编号须分别链接对应图片块/表题注/公式块锚点，正文引文（作者—年份或数字）须链接对应参考条目锚点；同一作者的多篇年份（如 Emanuel, 2005, 2013）须为每个年份分别链接各自条目，不得只链接一个年份；参考文献条目在有可靠对应时给出库内笔记 [[链接]]，有 DOI/URL 等外部来源时保留外部链接，无则不强造。仅删除经原文确认的段落编号。库内链接显示完整参考条目。表格转 Rich Table grid','',true,true);
if(!body.trim())throw new Error('完整正文为空，停止生成');
const result=render(d,profile,body,key);
if(target&&target.basename!==outputFilename)await tp.file.rename(outputFilename);
tR+=result.text;
%>
