//! Native conservative Markdown normalizer. Internal spans use UTF-8 byte
//! offsets; the published change ledger uses Unicode code-point offsets.
use crate::{files,figures,syntax::{self,Offsets,Line}};
use anyhow::{ensure,Result,Context};
use fancy_regex::Regex as Fancy;
use regex::Regex;
use serde_json::{json,Value};
use std::{collections::{HashMap,HashSet},fs,io::Write,path::Path,sync::OnceLock};

fn compile_rx(s:&str)->Regex{Regex::new(s).expect("static regex")}
macro_rules! rx {($s:expr)=>{{static R:OnceLock<Regex>=OnceLock::new();R.get_or_init(||compile_rx($s))}}}
macro_rules! fx {($s:expr)=>{{static R:OnceLock<Fancy>=OnceLock::new();R.get_or_init(||Fancy::new($s).expect("static regex"))}}}
const UNITS:&str=r"小时|分钟|秒钟|千米|公里|厘米|毫米|米|秒|节|年|milliseconds?|seconds?|minutes?|hours?|days?|weeks?|months?|years?|min|km|cm|mm|ms|kg|mg|kPa|Pa|Hz|m|h|s|g|[%％]";
const NUMBER:&str=r"[+−-]?(?:[0-9]+(?:\.[0-9]+)?|\.[0-9]+)";
fn quantities()->&'static Fancy{fx!(&format!(r"(?<![A-Za-z0-9_.:/+−-])(?P<n>{NUMBER})[ \t]*(?P<u>{UNITS})(?![A-Za-z0-9_])"))}
fn wrapped()->&'static Fancy{fx!(&format!(r"\A\$(?P<n>{NUMBER})\$[ \t]*(?P<u>{UNITS})(?![A-Za-z0-9_])"))}
fn split_percent()->&'static Fancy{fx!(r"(?<![A-Za-z0-9_.:/+−-])(?P<a>[+−-]?[0-9]+\.)\$(?P<b>[0-9]+)\\?[%％]\$")}
fn token()->&'static Fancy{fx!(concat!(
    r"(?m)^ {0,3}#{1,6}[ \t]+[^\r\n]*|^ {0,3}>[^\r\n]*|(?:^|(?<=\r)) {0,3}(?:\x60{3,}|~{3,})[^\r\n]*|^(?: {4}|\t)[^\r\n]*|",
    r"^ {0,3}\[(?:\\.|[^\]\\\r\n])+\]:[^\r\n]*|",
    r"\\\\[^\s<>]+|<!--|%%|\\[\s\S]|\x60+|\$\$|\$|!?\[|<|",
    r"(?i:(?<![A-Za-z0-9+.-])(?:[a-z][a-z0-9+.-]*://|www\.)[^\s<>]+)|",
    r"(?<![\w.])10\.\d{4,9}/[^\s<>]+|",
    r"[0-9]{4}/[0-9]{2}(?=年)|",
    r"(?P<path>(?:[A-Za-z]:[\\/]|(?:\.{0,2}/|~/)|(?<![\w.-])[\w.\-]+[/\\])(?:(?!!?\[\[)[^\s<>])*)|",
    r"(?i:(?<![\w.—-])[\w.—-]+\.(?:png|jpe?g|svg|gif|webp|pdf|md|csv|docx?|xlsx?|py|txt)\b)|",
    r"\^sec-[0-9]+(?:\.[0-9]+)+|\^[\w-]+|(?<![\w.+-])[\w.+-]+@[\w.-]+\.[A-Za-z]+"
))}
fn prefix(s:&str)->bool{rx!(r"(?i)(?:第|图|表|公式|方程|章节|文献|引理|定理|命题|推论|定义|例|Fig\.?|Figure|Table|Eq\.?|Section|Lemma|Theorem)\s*$").is_match(s)}
enum QuantityCheck{Convert,Skip,Ambiguous}
fn classify_quantity(text:&str,offsets:&Offsets,a:usize,b:usize,n:&str,u:&str)->Result<QuantityCheck>{
    let before=&text[offsets.previous(a,36)..a];let after=&text[b..offsets.next(b,32)];
    if u=="节"&&rx!(r"^(?:课|目|点|能|选|[、.．])").is_match(after){return Ok(QuantityCheck::Skip);}
    if prefix(before)||(u=="年"&&after.starts_with('级')){return Ok(QuantityCheck::Skip);}
    if u=="年"&&n.len()==4&&n.bytes().all(|b|b.is_ascii_digit())&&n.parse::<u32>().is_ok_and(|y|(1500..=2199).contains(&y)){
        return Ok(QuantityCheck::Skip);
    }
    if rx!(r"(?i)(?:UTC\s*)$").is_match(before)||rx!(r"(?i)^\s*UTC\b").is_match(after)||rx!(r"[A-Za-z_]\s*=\s*$").is_match(before){
        return Ok(QuantityCheck::Skip);
    }
    if rx!(r"[0-9]\s*(?:[-−–—~～至到×±]|[eE][+-]?)\s*$").is_match(before)||
        rx!(r"^(?:[/^²³·]|\s*[×±]|每|/)").is_match(after)||
        fx!(r"^[ \t]+(?:min|[kcm]?m|[kmg]?g|s|h|Hz|Pa)(?=[⁰¹²³⁴⁵⁶⁷⁸⁹⁺⁻^/·\s.,，。；;]|$)").is_match(after)?||
        before.trim_end().ends_with(['×','±','·','/'])||
        rx!(r"[0-9][,，]$|[±×]$").is_match(before){
        return Ok(QuantityCheck::Ambiguous);
    }
    Ok(QuantityCheck::Convert)
}
fn allowed(text:&str,offsets:&Offsets,a:usize,b:usize,n:&str,u:&str)->Result<bool>{
    Ok(matches!(classify_quantity(text,offsets,a,b,n,u)?,QuantityCheck::Convert))
}
fn math(n:&str,u:&str)->String{
    if matches!(u,"%"|"％"){return format!("{}{n}\\%$",'$');}
    let cmd=if u.chars().any(|c|('\u{3400}'..='\u{9fff}').contains(&c)){"text"}else{"mathrm"};
    format!("{}{n}\\,\\{cmd}{{{u}}}$",'$')
}
// Only link unambiguous, complete DOI tokens. Leave unfamiliar suffix syntax for review.
fn bare_doi(raw:&str)->Option<&str>{
    let token=raw.split(['，','。','；','：','）','】','”']).next()?.trim_end_matches(['.',',',';',':']);
    let mut doi=token;
    let opens=doi.bytes().filter(|b|*b==b'(').count();
    let closes=doi.bytes().filter(|b|*b==b')').count();
    for _ in opens..closes{doi=doi.strip_suffix(')')?;}
    if !rx!(r"^10\.[0-9]{4,9}/[A-Za-z0-9._;()/:-]+$").is_match(doi){return None;}
    let mut depth=0usize;
    for b in doi.bytes(){match b{b'('=>depth+=1,b')'=>depth=depth.checked_sub(1)?,_=>{}}}
    (depth==0).then_some(doi)
}
fn is_cjk(c:char)->bool{('\u{3400}'..='\u{9fff}').contains(&c)}
fn is_latin_math(c:char)->bool{c.is_ascii_alphanumeric()||c=='$'}
fn is_transparent_tag(s:&str)->bool{rx!(r"(?i)^</?(?:sup|sub)(?:[\s>][^>]*)?>$").is_match(s)}
fn strip_edge_tags_start(mut s:&str)->&str{
    while let Some(m)=rx!(r"(?i)^</?(?:sup|sub)(?:[\s>][^>]*)?>").find(s){s=&s[m.end()..];}
    s
}
fn strip_edge_tags_end(mut s:&str)->&str{
    while let Some(m)=rx!(r"(?i)</?(?:sup|sub)(?:[\s>][^>]*)?>$").find(s){s=&s[..m.start()];}
    s
}
fn link_visible_label(text:&str,links:&HashMap<usize,syntax::Link>,span:&Span)->Option<(usize,usize)>{
    if span.kind!="link"||text[span.a..].starts_with("!["){return None;}
    if let Some(l)=links.get(&span.a){
        if !l.image{return Some((l.label_start,l.label_end));}
        return None;
    }
    if text[span.a..span.b].starts_with("[[")&&text[span.a..span.b].ends_with("]]"){
        let x=span.a+2;let y=span.b-2;
        if let Some(i)=text[x..y].find('|'){return Some((x+i+1,y));}
        return Some((x,y));
    }
    None
}
fn visible_left_char(text:&str,spans:&[Span],links:&HashMap<usize,syntax::Link>,mut idx:usize)->Option<(char,bool)>{
    let mut crossed=false;
    loop{
        if let Ok(i)=spans.binary_search_by_key(&idx,|s|s.b){
            let s=&spans[i];
            if s.kind=="literal"&&is_transparent_tag(&text[s.a..s.b]){crossed=true;idx=s.a;continue;}
            if let Some((la,lb))=link_visible_label(text,links,s){
                let ch=strip_edge_tags_end(&text[la..lb]).chars().next_back();
                return ch.map(|c|(c,true));
            }
            if s.kind=="math"&&crossed{return text[..idx].chars().next_back().map(|c|(c,true));}
            return None;
        }
        let ch=text[..idx].chars().next_back()?;
        if matches!(ch,'\r'|'\n'){return None;}
        return Some((ch,crossed));
    }
}
fn visible_right_char(text:&str,spans:&[Span],links:&HashMap<usize,syntax::Link>,mut idx:usize)->Option<(char,bool)>{
    let mut crossed=false;
    loop{
        if let Ok(i)=spans.binary_search_by_key(&idx,|s|s.a){
            let s=&spans[i];
            if s.kind=="literal"&&is_transparent_tag(&text[s.a..s.b]){crossed=true;idx=s.b;continue;}
            if let Some((la,lb))=link_visible_label(text,links,s){
                let ch=strip_edge_tags_start(&text[la..lb]).chars().next();
                return ch.map(|c|(c,true));
            }
            if s.kind=="math"&&crossed{return text[idx..].chars().next().map(|c|(c,true));}
            return None;
        }
        let ch=text[idx..].chars().next()?;
        if matches!(ch,'\r'|'\n'){return None;}
        return Some((ch,crossed));
    }
}

#[derive(Clone,Copy,Debug,Default)]
pub struct Options{pub strip_display_trailing_punctuation:bool,pub normalize_line_endings:bool,pub preserve_source_language:bool,pub translated_footer:bool,pub preserve_math:bool}
pub(crate) fn zotero_footer_label(translated: bool) -> &'static str {
    if translated { "Zotero\u{539f}\u{6761}\u{76ee}" } else { "Zotero Item" }
}

#[derive(Default)]
pub(crate) struct SectionHeadings {
    counters: [usize; 5],
    supplemental: bool,
}

impl SectionHeadings {
    pub(crate) fn next_max_level(&self) -> usize {
        self.counters.iter().rposition(|number| *number != 0).map_or(2, |depth| depth + 3)
    }

    // Return the expected heading level and the precise prefix edit. The
    // title body stays intact, including original appendix labels.
    pub(crate) fn correction(&mut self, level: usize, title: &str) -> Option<(usize, usize, String)> {
        self.format(level, title, crate::validate::heading_number_prefix(title))
    }

    pub(crate) fn new_heading(&mut self, level: usize, title: &str) -> (usize, String) {
        match self.correction(level, title) {
            Some((level, removed, prefix)) => (level, format!("{prefix}{}", &title[removed..])),
            None => (level, title.to_owned()),
        }
    }

    fn format(&mut self, level: usize, title: &str, old_prefix: &str) -> Option<(usize, usize, String)> {
        if level == 1 {
            return None;
        }
        let unnumbered = &title[old_prefix.len()..];
        let (visible, _) = crate::validate::mask_comments(unnumbered, None);
        let label = visible.trim().trim_end_matches([':', '：']).trim_end().to_ascii_lowercase();
        if label.is_empty() {
            return None;
        }
        if rx!(r"^(?:zotero ?原条目|zotero item|\[(?:zotero ?原条目|zotero item)\]\(zotero://select/[^\s)]+\))$").is_match(&label) {
            return (level != 2 || !old_prefix.is_empty()).then(|| (2, old_prefix.len(), String::new()));
        }
        if matches!(label.as_str(), "abstract" | "摘要" | "中文摘要" | "英文摘要") && !self.supplemental {
            return (level != 2 || !old_prefix.is_empty()).then(|| (2, old_prefix.len(), String::new()));
        }
        let supplemental = rx!(r"^(?:supplement(?:ary|al)?[ \t]+(?:materials?|information)|supplements?|supporting information)(?:$|[\s:：()（）])|^(?:补充材料|补充资料|补充信息)").is_match(&label);
        let appendix = rx!(r"^(?:appendix|appendices)(?:$|[\s[:punct:]：—–])|^附录").is_match(&label);
        let references = crate::validate::bibliography_heading(visible.trim());
        let statement = matches!(label.as_str(),
            "code availability" | "data availability" | "code and data availability" |
            "ai usage statement" | "video supplement" | "author contributions" |
            "competing interests" | "disclaimer" | "financial support" | "review statement" |
            "acknowledgements" | "acknowledgments" | "abstract" |
            "代码可用性" | "数据可用性" | "代码和数据可用性" | "ai使用声明" | "ai 使用声明" |
            "视频补充材料" | "视频补充" | "补充视频" | "补充视频说明" | "作者贡献" | "利益冲突" |
            "免责声明" | "出版声明" | "经费支持" | "资金支持" | "资助" | "审稿声明" |
            "审稿说明" | "评审声明" | "致谢" | "摘要" | "中文摘要" | "英文摘要");
        let expected_level = if supplemental || (!self.supplemental && (references || appendix || statement)) {
            2
        } else {
            level.min(self.next_max_level())
        };
        if expected_level == 2 {
            self.supplemental = supplemental;
        }
        let depth = expected_level - 2;
        self.counters[depth] += 1;
        self.counters[depth + 1..].fill(0);
        let prefix = self.counters[..=depth].iter().map(usize::to_string)
            .collect::<Vec<_>>().join(".") + " ";
        (expected_level != level || prefix != old_prefix).then_some((expected_level, old_prefix.len(), prefix))
    }
}

#[derive(Clone,Debug)]
struct Span{a:usize,b:usize,kind:&'static str}
#[derive(Clone,Debug)]
struct Edit{a:usize,b:usize,rule:&'static str,after:String}
struct Pass<'a>{text:&'a str,rows:Vec<Line>,offsets:Offsets,options:Options,display_whole_rows:HashSet<usize>,display_end_rows:HashSet<usize>,heading_renames:HashMap<String,String>,spans:Vec<Span>,edits:Vec<Edit>,issues:Vec<Value>}
impl<'a> Pass<'a>{
    fn new(text:&'a str,options:Options)->Self{Self{text,rows:syntax::lines(text),offsets:Offsets::new(text),options,display_whole_rows:HashSet::new(),display_end_rows:HashSet::new(),heading_renames:HashMap::new(),spans:vec![],edits:vec![],issues:vec![]}}
    fn link_video_mentions(&mut self, spans: &[Span], links: &HashMap<usize, syntax::Link>) {
        let text = self.text;
        if !text.contains("^mov-") { return; }
        let mut anchors = HashMap::new();
        for (index, row) in self.rows.iter().copied().enumerate() {
            let body = syntax::body(text, row);
            let Some(anchor) = crate::validate::anchor(body).filter(|id| rx!(r"^mov-s[0-9]+$").is_match(id)) else { continue; };
            let embed_row = if crate::validate::whole_anchor(body).is_some() {
                self.rows[..index].iter().rev().find(|row| !syntax::body(text, **row).trim().is_empty()).copied()
            } else { Some(row) };
            let embed = embed_row.is_some_and(|row| {
                let start = row.start + syntax::body(text, row).len() - syntax::body(text, row).trim_start().len();
                let i = spans.partition_point(|span| span.b <= start);
                spans.get(i).is_some_and(|span| span.a == start && span.kind == "link"
                    && text[start..span.b].starts_with("![[")
                    && rx!(r"(?i)\.(?:mp4|webm|mov|m4v|ogv)(?:\||\]\])").is_match(&text[start..span.b]))
            });
            let entry = anchors.entry(anchor).or_insert((0, false));
            entry.0 += 1;
            entry.1 |= embed;
        }
        let valid = |id: &str| anchors.get(id) == Some(&(1, true));
        let mut bibliography = None;
        let mut paragraphs = Vec::<(usize, usize)>::new();
        let mut paragraph = None::<(usize, usize)>;
        for row in self.rows.iter().copied() {
            let body = syntax::body(text, row);
            let i = spans.partition_point(|span| span.b <= row.start);
            let block = spans.get(i).filter(|span| span.a <= row.start && span.b >= row.body_end);
            let heading = block.filter(|span| span.kind == "literal" && span.a == row.start)
                .and_then(|_| crate::validate::heading(body));
            if let Some((level, title)) = heading {
                if bibliography.is_some_and(|parent| level <= parent) { bibliography = None; }
                if bibliography.is_none() && crate::validate::bibliography_heading(title) {
                    bibliography = Some(level);
                }
            }
            let excluded = bibliography.is_some() || heading.is_some() || body.trim().is_empty()
                || block.is_some_and(|span| !matches!(span.kind, "link" | "code" | "math"))
                || crate::validate::whole_anchor(body).is_some()
                || crate::validate::anchor(body).is_some_and(|id| id.starts_with("mov-"))
                || rx!(r"^ {0,3}(?:-{3,}|\*{3,}|_{3,})[ \t]*$").is_match(body);
            let new_item = rx!(r"^ {0,3}(?:[-+*]|[0-9]+[.)])[ \t]+").is_match(body);
            if excluded || new_item {
                paragraphs.extend(paragraph.take());
            }
            if !excluded {
                paragraph.get_or_insert((row.start, row.body_end)).1 = row.body_end;
            }
        }
        paragraphs.extend(paragraph);

        for (begin, end) in paragraphs {
            let i = spans.partition_point(|span| span.b <= begin);
            let protected = &spans[i..spans.partition_point(|span| span.a < end)];
            let mentions = rx!(r"(?i)\b(?:video supplement|supplementary video|video)[ \t]+s([0-9]+)\b|(?:补充视频|视频)[ \t]*s([0-9]+)|\b(?:the video supplement|the supplementary video)\b|补充视频|视频截图");
            let mut targets = HashSet::new();
            for span in protected {
                if span.kind != "link" { continue; }
                let target = links.get(&span.a).filter(|link| !link.image).map(|link| link.href.as_str())
                    .or_else(|| text[span.a..span.b].strip_prefix("[[")?.strip_suffix("]]")?.split('|').next());
                if let Some(id) = target.and_then(|target| target.strip_prefix("#^"))
                    .filter(|id| rx!(r"^mov-s[0-9]+$").is_match(id)) {
                    targets.insert(id.to_owned());
                }
            }
            let mut pending = Vec::new();
            for hit in mentions.captures_iter(&text[begin..end]) {
                let value = hit.get(0).unwrap();
                let (start, end) = (begin + value.start(), begin + value.end());
                if protected.iter().any(|span| start < span.b && end > span.a) { continue; }
                let explicit = hit.get(1).or_else(|| hit.get(2)).map(|n| format!("mov-s{}", n.as_str()));
                if let Some(id) = &explicit { targets.insert(id.clone()); }
                pending.push((start, end, explicit));
            }
            for (start, end, id) in pending {
                let target = id.as_ref().or_else(|| (targets.len() == 1).then(|| targets.iter().next()).flatten());
                if let Some(target) = target.filter(|id| valid(id)) {
                    self.edit(start, end, "supplement_video_link", format!("[{}](<#^{target}>)", &text[start..end]));
                }
            }
        }
    }

    fn normalize_section_anchors(&mut self, spans:&[Span], links:&HashMap<usize,syntax::Link>){
        let text=self.text;
        let mut existing=HashSet::new();
        let mut dotted=Vec::new();
        for span in spans.iter().filter(|s|s.kind=="literal"&&text[s.a..s.b].starts_with('^')) {
            let id=&text[span.a+1..span.b];
            let row=self.rows[syntax::row_at(&self.rows,span.a)];
            if !text[span.b..row.body_end].trim().is_empty() ||
                (span.a!=row.start&&!text[row.start..span.a].ends_with(char::is_whitespace)){continue;}
            if rx!(r"^sec-[0-9]+(?:\.[0-9]+)+$").is_match(id){dotted.push((span,id));}
            else{existing.insert(id.to_owned());}
        }
        let mut targets=HashMap::new();
        for (_,id) in &dotted {
            *targets.entry(id.replace('.',"-")).or_insert(0)+=1;
        }
        let mut replacements=HashMap::new();
        for (span,id) in dotted {
            let replacement=id.replace('.',"-");
            if existing.contains(&replacement) || targets[&replacement]>1 {
                self.issue("SECTION_ANCHOR_COLLISION",span.a,"小节锚点与已有锚点冲突。","error");
                continue;
            }
            self.edit(span.a+1,span.b,"section_anchor",replacement.clone());
            replacements.insert(id,replacement);
        }
        for span in spans.iter().filter(|s|s.kind=="link") {
            if let Some(link)=links.get(&span.a).filter(|l|!l.image) {
                let decoded=percent_encoding::percent_decode_str(&link.href).decode_utf8_lossy();
                if let Some(new)=decoded.strip_prefix("#^").and_then(|id|replacements.get(id)) {
                    if let Some((start,end,_))=syntax::image_destination_span(text,link){
                        self.edit(start,end,"section_anchor_link",format!("#^{new}"));
                    }
                }
            }else if let Some(inner)=text[span.a..span.b].strip_prefix("[[#^").and_then(|s|s.strip_suffix("]]")) {
                let id=inner.split_once('|').map_or(inner,|(id,_)|id);
                let decoded=percent_encoding::percent_decode_str(id).decode_utf8_lossy();
                if let Some(new)=replacements.get(decoded.as_ref()) {
                    self.edit(span.a+4,span.a+4+id.len(),"section_anchor_link",new.clone());
                }
            }
        }
    }
    fn clean_cjk_scalar(s:&str)->Result<Option<String>>{
        let mut mask:Vec<(usize,usize)>=Vec::new();
        let mut i=0usize;
        while i<s.len(){
            let rest=&s[i..];
            if rest.starts_with('`'){
                let width=rest.bytes().take_while(|c|*c==b'`').count();
                let mut cur=i+width;
                while let Some(pos)=s[cur..].find(&"`".repeat(width)){
                    let cand=cur+pos;
                    if s[cand..].bytes().take_while(|c|*c==b'`').count()==width{
                        mask.push((i,cand+width));
                        cur=cand+width;break;
                    }
                    cur=cand+1;
                }
                i=cur;continue;
            }
            if rest.starts_with('$')&&!rest.starts_with("$$")&&!syntax::escaped(s,i){
                let mut cur=i+1;
                while let Some(pos)=s[cur..].find('$'){
                    let cand=cur+pos;
                    if !syntax::escaped(s,cand){
                        mask.push((i+1,cand));
                        cur=cand+1;break;
                    }
                    cur=cand+1;
                }
                i=cur;continue;
            }
            i+=rest.chars().next().map_or(1,char::len_utf8);
        }
        let spaces=fx!(r"(?<=[\u{3400}-\u{9fff}]) +(?=[0-9A-Za-z$])|(?<=[0-9A-Za-z$]) +(?=[\u{3400}-\u{9fff}])");
        let mut cuts=Vec::new();
        let mut pos=0usize;
        while let Some(m)=spaces.find_from_pos(s,pos)?{
            let a=m.start();let b=m.end();pos=b;
            if mask.iter().any(|&(ma,mb)|a>=ma&&b<=mb){continue;}
            cuts.push((a,b));
        }
        if cuts.is_empty(){return Ok(None);}
        let mut out=String::with_capacity(s.len());
        let mut cur=0usize;
        for (a,b) in cuts{out.push_str(&s[cur..a]);cur=b;}
        out.push_str(&s[cur..]);
        Ok(Some(out))
    }
    fn clean_rich_table_cjk_space(&mut self,a:usize,b:usize)->Result<()>{
        let raw=&self.text[a..b];
        let rows=syntax::lines(raw);
        let (Some(first),Some(last))=(rows.iter().find(|r|raw[..r.end].ends_with(['\r','\n'])),rows.last()) else{return Ok(());};
        let opening=first.end;
        let closing=last.start;
        if opening>=closing{return Ok(());}
        let payload_lines=|body:&str|body.replace("\r\n","\n").replace('\r',"\n").split_terminator('\n').map(str::to_owned).collect::<Vec<_>>();
        let inner=payload_lines(&raw[opening..closing]);
        let preceding_eol=|offset:usize|{
            if raw[..offset].ends_with("\r\n"){"\r\n"}else if raw[..offset].ends_with('\r'){"\r"}else{"\n"}
        };
        let wrapper=crate::validate::table_wrapper(&inner);
        if wrapper==crate::validate::TableWrapper::Invalid{self.issue("TABLE_YAML_WRAPPER",a,"Rich Table 包裹不完整或包含多个文档标记。","review");return Ok(());}
        let Ok(doc)=crate::yaml_nodes::load(&crate::validate::rich_payload(&inner)) else{
            self.issue("TABLE_YAML",a,"Rich Table 需要一份可解析的 YAML/JSON。","review");
            return Ok(());
        };
        let mut val=doc.value;
        if !val.is_object(){return Ok(());}
        let wrap=wrapper==crate::validate::TableWrapper::Absent && matches!(val["version"].as_u64(),Some(2|3));
        let mut changed=false;
        fn walk_sheet(sheet:&mut Value,changed:&mut bool)->Result<()>{
            for key in ["title","footer"]{
                if let Some(s)=sheet.get(key).and_then(Value::as_str){
                    if let Some(clean)=Pass::clean_cjk_scalar(s)?{sheet[key]=json!(clean);*changed=true;}
                }
            }
            if let Some(cols)=sheet.get_mut("columns").and_then(Value::as_array_mut){
                for col in cols{
                    if let Some(s)=col.get("name").and_then(Value::as_str){
                        if let Some(clean)=Pass::clean_cjk_scalar(s)?{col["name"]=json!(clean);*changed=true;}
                    }
                }
            }
            if let Some(rows)=sheet.get_mut("rows").and_then(Value::as_array_mut){
                for row in rows{
                    if let Some(cells)=row.get_mut("cells").and_then(Value::as_object_mut){
                        for v in cells.values_mut(){
                            if let Some(s)=v.as_str(){
                                if let Some(clean)=Pass::clean_cjk_scalar(s)?{*v=json!(clean);*changed=true;}
                            }
                        }
                    }
                }
            }
            Ok(())
        }
        if val["version"]==3{
            for key in ["title","footer"]{
                if let Some(s)=val.get(key).and_then(Value::as_str){
                    if let Some(clean)=Self::clean_cjk_scalar(s)?{val[key]=json!(clean);changed=true;}
                }
            }
            if let Some(sheets)=val.get_mut("sheets").and_then(Value::as_array_mut){
                for sheet in sheets{if sheet.is_object(){walk_sheet(sheet,&mut changed)?;}}
            }
        }else{
            walk_sheet(&mut val,&mut changed)?;
        }
        if !changed || self.options.preserve_source_language{
            if wrap{
                for offset in [opening,closing]{
                    let eol=preceding_eol(offset);
                    self.edit(a+offset,a+offset,"table_yaml_wrapper",format!("---{eol}"));
                }
            }
            return Ok(());
        }
        // Keep source spelling when removing visible spaces yields exactly the intended data.
        // Leave comments untouched. Escaped/multiline values can require a semantic re-emit.
        let mut payload=String::new();
        for line in raw[opening..closing].split_inclusive(['\r','\n']){
            let (prefix,tail)=line.split_at(line.find('#').unwrap_or(line.len()));
            payload.push_str(Self::clean_cjk_scalar(prefix)?.as_deref().unwrap_or(prefix));
            payload.push_str(tail);
        }
        let probe=payload_lines(&payload);
        let preserves_data=crate::yaml_nodes::load(&crate::validate::rich_payload(&probe)).is_ok_and(|doc|doc.value==val);
        let eol=preceding_eol(opening);
        if preserves_data{
            if wrap{payload=format!("---{eol}{payload}---{}",preceding_eol(closing));}
        }else{
            let Ok(dumped)=crate::yaml_emit::dump(&val) else{return Ok(());};
            payload=if wrap||wrapper==crate::validate::TableWrapper::Paired{format!("---\n{dumped}---\n")}else{dumped};
            if eol!="\n"{payload=payload.replace('\n',eol);}
        }
        self.edit(a+opening,a+closing,"table_cjk_space",payload);
        Ok(())
    }
    fn heading_cjk_space(&mut self,a:usize,b:usize)->Result<()>{
        let line=&self.text[a..b];
        let body_start=if let Some(m)=rx!(r"^ {0,3}#{1,6}[ \t]+(?:[0-9]+(?:\.[0-9]+)*(?:[.、:：])?[ \t]+)?(?:(?:附录[ \t]*[A-Z](?:\.[0-9]+)*|[A-Z](?:\.[0-9]+)+)[ \t]+)?").find(line){
            a+m.end()
        }else{
            return Ok(());
        };
        if body_start>=b{return Ok(());}
        let sub=&self.text[body_start..b];
        let mut mask_ranges:Vec<(usize,usize)>=Vec::new();
        let mut i=0usize;
        while i<sub.len(){
            let rest=&sub[i..];
            if rest.starts_with('`'){
                let width=rest.bytes().take_while(|c|*c==b'`').count();
                let mut cur=i+width;
                while let Some(pos)=sub[cur..].find(&"`".repeat(width)){
                    let cand=cur+pos;
                    if sub[cand..].bytes().take_while(|c|*c==b'`').count()==width{
                        mask_ranges.push((body_start+i,body_start+cand+width));
                        cur=cand+width;break;
                    }
                    cur=cand+1;
                }
                i=cur;continue;
            }
            if rest.starts_with('$')&&!rest.starts_with("$$")&&!syntax::escaped(sub,i){
                let mut cur=i+1;
                while let Some(pos)=sub[cur..].find('$'){
                    let cand=cur+pos;
                    if !syntax::escaped(sub,cand){
                        mask_ranges.push((body_start+i,body_start+cand+1));
                        cur=cand+1;break;
                    }
                    cur=cand+1;
                }
                i=cur;continue;
            }
            i+=rest.chars().next().map_or(1,char::len_utf8);
        }
        let mut local_edits:Vec<(usize,usize)>=Vec::new();
        let links=syntax::scan_links(sub);
        for l in links{
            if l.label_end+1<l.end{mask_ranges.push((body_start+l.label_end+1,body_start+l.end));}
            let la=body_start+l.start;let lb=body_start+l.end;
            if !l.image{
                let inner=strip_edge_tags_end(strip_edge_tags_start(&self.text[body_start+l.label_start..body_start+l.label_end]));
                if let Some(rc)=inner.chars().next(){
                    let before_len=self.text[body_start..la].trim_end_matches(' ').len();
                    let space_a=body_start+before_len;
                    if space_a<la{
                        if let Some(lc)=self.text[body_start..space_a].chars().next_back(){
                            if (is_cjk(lc)&&is_latin_math(rc))||(is_latin_math(lc)&&is_cjk(rc)){
                                local_edits.push((space_a,la));
                            }
                        }
                    }
                }
                if let Some(lc)=inner.chars().next_back(){
                    let after_spaces=self.text[lb..b].bytes().take_while(|c|*c==b' ').count();
                    if after_spaces>0{
                        let space_b=lb+after_spaces;
                        if let Some(rc)=self.text[space_b..b].chars().next(){
                            if (is_cjk(lc)&&is_latin_math(rc))||(is_latin_math(lc)&&is_cjk(rc)){
                                local_edits.push((lb,space_b));
                            }
                        }
                    }
                }
            }
        }
        mask_ranges.sort_by_key(|r|r.0);
        let spaces=fx!(r"(?<=[\u{3400}-\u{9fff}]) +(?=[0-9A-Za-z$])|(?<=[0-9A-Za-z$]) +(?=[\u{3400}-\u{9fff}])");
        let mut pos=body_start;
        while let Some(m)=spaces.find_from_pos(&self.text[..b],pos)?{
            let s=m.start();let e=m.end();pos=e;
            if mask_ranges.iter().any(|&(ma,mb)|s>=ma&&e<=mb){continue;}
            local_edits.push((s,e));
        }
        if !local_edits.is_empty(){
            local_edits.sort_unstable();
            local_edits.dedup();
            let mut new_line=String::with_capacity(b-a);
            let mut cur=a;
            for &(ea,eb) in &local_edits{
                if ea<cur{continue;}
                self.edit(ea,eb,"cjk_space","");
                new_line.push_str(&self.text[cur..ea]);
                cur=eb;
            }
            new_line.push_str(&self.text[cur..b]);
            let h_rx=rx!(r"^ {0,3}(#{1,6})[ \t]+(.+?)[ \t]*#*[ \t]*$");
            if let (Some(co),Some(cn))=(h_rx.captures(line.trim_end_matches(['\r','\n'])),h_rx.captures(new_line.trim_end_matches(['\r','\n']))){
                let old_t=co.get(2).unwrap().as_str();
                let new_t=cn.get(2).unwrap().as_str();
                if old_t!=new_t{self.heading_renames.insert(old_t.to_owned(),new_t.to_owned());}
            }
        }
        Ok(())
    }
    fn issue(&mut self,code:&str,at:usize,message:&str,severity:&str){
        let line=if self.rows.is_empty(){1}else if at==self.text.len(){self.rows.len()+1}else{syntax::row_at(&self.rows,at)+1};
        self.issues.push(json!({"code":code,"line":line,"start":self.offsets.index(at),"message":message,"severity":severity}));
    }
    fn protect(&mut self,a:usize,b:usize,kind:&'static str)->usize{if b>a{self.spans.push(Span{a,b,kind});}b}
    fn edit(&mut self,a:usize,b:usize,rule:&'static str,after:impl Into<String>){self.edits.push(Edit{a,b,rule,after:after.into()});}
    fn prose(&mut self,a:usize,b:usize)->Result<()>{
        if a>=b{return Ok(());}
        let text=self.text;let end=&text[..b];let mut pos=a;
        while let Some(c)=quantities().captures_from_pos(end,pos)?{
            let m=c.get(0).unwrap();let n=c.name("n").unwrap().as_str();let u=c.name("u").unwrap().as_str();
            match classify_quantity(text,&self.offsets,m.start(),m.end(),n,u)?{
                QuantityCheck::Convert if !self.options.preserve_math=>self.edit(m.start(),m.end(),"quantity",math(n,u)),
                QuantityCheck::Ambiguous=>self.issue("AMBIGUOUS_QUANTITY",m.start(),"编号、日期、范围或复合单位需核对。","review"),
                QuantityCheck::Convert|QuantityCheck::Skip=>{}
            }
            pos=m.end();
        }
        let ambiguous=fx!(r"(?<![\w.])\d+(?:\.\d+)?[ \t]+[A-Za-zµμ°]+\b");let mut pos=a;
        while let Some(m)=ambiguous.find_from_pos(end,pos)?{
            if !quantities().find_from_pos(text,m.start())?.is_some_and(|q|q.start()==m.start()){
                self.issue("UNCLASSIFIED_UNIT",m.start(),"保留未识别的数值与拉丁文字组合。","review");
            }pos=m.end();
        }
        for m in rx!(r"[\u{2010}-\u{2015}]").find_iter(&text[a..b]){
            let start=a+m.start();let finish=a+m.end();
            match syntax::classify_dash(&text[a..start],m.as_str(),&text[finish..b]){
                syntax::Dash::Numeric=>self.issue("AMBIGUOUS_RANGE",start,"保留数值之间的横线，待确认是范围还是减法。","review"),
                syntax::Dash::Hyphen=>self.edit(start,finish,"dash","-"),
                syntax::Dash::Preserve=>{}
            }
        }
        let spaces=fx!(r"(?<=[\u{3400}-\u{9fff}]) +(?=[0-9A-Za-z$])|(?<=[0-9A-Za-z$]) +(?=[\u{3400}-\u{9fff}])");
        let mut pos=self.offsets.previous(a,1);let end=&text[..self.offsets.next(b,1)];
        while let Some(m)=spaces.find_from_pos(end,pos)?{
            let start=m.start();let finish=m.end();pos=finish;
            let line_start=self.rows[syntax::row_at(&self.rows,start)].start;
            if rx!(r"^ {0,3}#{1,6}[ \t]+(?:[0-9]+(?:\.[0-9]+)*|[A-Z](?:\.[0-9]+)+)$").is_match(&text[line_start..start]){continue;}
            if a<=start&&finish<=b{self.edit(start,finish,"cjk_space","");}
        }Ok(())
    }
    fn scan(&mut self,links_only:bool)->Result<()>{
        let text=self.text;
        let links:HashMap<_,_>=syntax::scan_links(text).into_iter().map(|l|(l.start,l)).collect();
        let link_starts:std::collections::BTreeSet<_>=links.keys().copied().collect();
        let mut labels=Vec::new();let mut pos=0;
        if self.rows.first().is_some_and(|l|syntax::body(text,*l).trim_start_matches('\u{feff}')=="---"){
            let end=self.rows.iter().skip(1).find(|l|matches!(syntax::body(text,**l),"---"|"...")).map(|r|r.end);
            if end.is_none(){self.issue("UNCLOSED_YAML",0,"前置 YAML 缺少结束标记。","review");}
            pos=self.protect(0,end.unwrap_or(text.len()),"yaml");
        }
        while let Some(captures)=token().captures_from_pos(text,pos)?{
            let m=captures.get(0).unwrap();
            let a=m.start();
            let b=if captures.name("path").is_some(){link_starts.range(a+1..m.end()).next().copied().unwrap_or(m.end())}else{m.end()};
            let raw=&text[a..b];let row=syntax::row_at(&self.rows,a);
            let at_start=a==self.rows[row].start;let mut kind="literal";let mut end=Some(b);
            let markdown_start=|offset:usize|offset==0 || matches!(text.as_bytes()[offset-1],b'\r'|b'\n');
            let fence=if at_start && markdown_start(a){rx!(r"^ {0,3}(\x60{3,}|~{3,})(.*)$").captures(raw)}else{None};
            if at_start&&rx!(r"^ {0,3}>").is_match(raw){
                let mut last=row;while last+1<self.rows.len()&&!syntax::body(text,self.rows[last+1]).trim().is_empty(){last+=1;}
                end=Some(self.rows[last].body_end);kind="quote";
            }else if let Some(c)=fence{
                let mark=c.get(1).unwrap().as_str();let info=c.get(2).unwrap().as_str();let marker=mark.as_bytes()[0];
                end=self.rows.iter().skip(row+1).find(|r|{
                    if !markdown_start(r.start){return false;}
                    let line=syntax::body(text,**r);let trim=line.trim_start_matches(' ');let n=trim.bytes().take_while(|v|*v==marker).count();
                    line.len()-trim.len()<=3&&n>=mark.len()&&trim[n..].bytes().all(|b|matches!(b,b' '|b'\t'))
                }).map(|r|r.body_end);
                kind=if info.trim()=="rich-table"{"table"}else{"fence"};
                if kind=="table"{self.issue("RICH_TABLE_PROTECTED",a,"表格按原字节边界保留，结构与字段由表格验收器核对。","info");}
            }else if at_start&&rx!(r"^ {0,3}\[(?:\\.|[^\]\\\r\n])+\]:").is_match(raw){
                let last=syntax::reference_definition_end(text,&self.rows,row).unwrap_or(row);end=Some(self.rows[last].end);
            }else if raw.starts_with('\x60'){
                let width=raw.len();let mut close=None;let mut i=b;
                while let Some(next)=text[i..].find('\x60'){
                    let start=i+next;let n=text[start..].bytes().take_while(|b|*b==b'\x60').count();
                    if n==width{close=Some(start+n);break;}i=start+n;
                }end=close;kind="code";
            }else if matches!(raw,r"\("|r"\["){
                if raw==r"\["&&(text[b..].starts_with('[')||text[..a].ends_with("<sup>")){
                    end=Some(b);kind="literal";
                }else{
                    let closer=if raw==r"\("{r"\)"}else{r"\]"};end=text[b..].find(closer).map(|i|b+i+closer.len());
                    kind=if raw==r"\("{"math"}else{"display"};
                }
            }else if matches!(raw,"<!--"|"%%"|"$$"|"$"){
                if raw=="$"&&!self.options.preserve_math{
                    let start=self.offsets.previous(a,128);
                    if let Some(s)=rx!(r"[+−-]?[0-9]+\.$").find(&text[start..a]){
                        let repair_start=start+s.start();
                        let repair=split_percent().captures_from_pos(text,repair_start)?.filter(|c|c.get(0).unwrap().start()==repair_start);
                        if let Some(c)=repair.filter(|_|repair_start>=pos){
                            let rm=c.get(0).unwrap();
                            if prefix(&text[self.offsets.previous(repair_start,36)..repair_start]){
                                self.issue("AMBIGUOUS_SPLIT_DECIMAL",a,"编号后紧接百分数，保留原文边界。","review");
                                let trailing=text[rm.end()..].bytes().take_while(|v|matches!(*v,b' '|b'\t')).count();
                                pos=self.protect(repair_start,rm.end()+trailing,"math");continue;
                            }
                            self.edit(repair_start,rm.end(),"split_percent",format!("{}{}{}\\%$",'$',c.name("a").unwrap().as_str(),c.name("b").unwrap().as_str()));
                            pos=self.protect(repair_start,rm.end(),"math");continue;
                        }
                        self.issue("AMBIGUOUS_SPLIT_DECIMAL",a,"小数点紧接数学边界，无法唯一确定数值或百分号归属。","review");
                    }
                }
                let delimiter=if raw=="<!--"{"-->"}else{raw};let mut from=b;end=None;
                while let Some(i)=text[from..].find(delimiter){
                    let i=from+i;if !syntax::escaped(text,i){end=Some(i+delimiter.len());break;}from=i+delimiter.len();
                }
                kind=match raw{"$"=>"math","$$"=>"display",_=>"comment"};
                if raw=="$"&&!self.options.preserve_math{
                    if let Some(c)=wrapped().captures(&text[a..])?{
                        let finish=a+c.get(0).unwrap().end();let n=c.name("n").unwrap().as_str();let u=c.name("u").unwrap().as_str();
                        if allowed(text,&self.offsets,a,finish,n,u)?{end=Some(finish);self.edit(a,finish,"split_quantity",math(n,u));}
                    }
                }
            }else if raw.starts_with("10."){
                if let Some(doi)=bare_doi(raw){
                    end=Some(a+doi.len());
                    self.edit(a,a+doi.len(),"doi_link",format!("[{doi}](https://doi.org/{doi})"));
                }
            }else if matches!(raw,"["|"!["){
                end=syntax::balanced(text,b-1,'[',']');
                if let Some(e)=end{
                    if let Some(link)=links.get(&a){
                        end=Some(link.end);
                        if !link.image{labels.push((link.label_start,link.label_end));}
                    }else if syntax::ch_at(text,e)==Some('('){
                        end=None;
                    }else if raw=="["&&text[a..].starts_with("[["){
                        if let Some(i)=text[b..e].find('|'){let x=b+i+1;let y=e.saturating_sub(2);if x<=y{labels.push((x,y));}}
                    }else if syntax::ch_at(text,e)==Some('['){end=syntax::balanced(text,e,'[',']');}
                }kind="link";
            }else if raw=="<"&&rx!(r"^(?:/?[A-Za-z!]|https?://)").is_match(&text[b..]){
                end=rx!(r#"^(?:[^>"']|"[^"]*"|'[^']*')*>"#).find(&text[b..]).map(|m|b+m.end());
                if let (Some(e),Some(c))=(end,fx!(r"(?i)^<(code|pre)(?=[\s>])").captures(&text[a..])?){
                    let tag=c.get(1).unwrap().as_str().to_ascii_lowercase();
                    let closer=if tag=="code"{rx!(r"(?i)</code\s*>")}else{rx!(r"(?i)</pre\s*>")};
                    end=closer.find(&text[e..]).map(|m|e+m.end());kind="html_code";
                }
            }
            if let Some(confirmed_end)=end.filter(|_|kind=="link" && raw=="[" && text[..a].ends_with('~')){
                let tilde=a-1;
                let link=&text[a..confirmed_end];
                let target=links.get(&a).filter(|l|!l.image && l.end==confirmed_end).map(|l|l.href.as_str()).or_else(||{
                    let wiki=link.strip_prefix("[[")?.strip_suffix("]]")?;
                    (!wiki.contains(['[',']','\r','\n'])).then(||wiki.split('|').next().unwrap_or(wiki))
                });
                if target.is_some_and(|s|s.strip_prefix('#').is_some_and(|fragment|!fragment.trim_matches(|c:char|c=='^'||c.is_whitespace()).is_empty()))
                    && !syntax::escaped(text,tilde) && rx!(r"(?:第|图|表|式|方程|章节|文献|引理|定理|命题|推论|定义|例|算法|附录)$").is_match(&text[self.offsets.previous(tilde,2)..tilde]) {
                    self.edit(tilde,a,"object_link_tilde","");
                }
            }
            if end.is_none(){self.issue(&format!("UNCLOSED_{}",kind.to_uppercase()),a,"未找到可确认的闭合边界，保留余下原文。","review");end=Some(text.len());if kind=="table"{kind="fence";}}
            let mut end_val=end.unwrap();
            if kind=="display" && raw=="$$"{
                let first_row=syntax::row_at(&self.rows,a);
                let last_row=syntax::row_at(&self.rows,end_val.saturating_sub(1));
                let row_end=self.rows[last_row].body_end;
                let before_open=self.text[self.rows[first_row].start..a].trim().is_empty();
                let after_close=&self.text[end_val..row_end];
                let close_dollar_end=end_val;
                if before_open && !after_close.is_empty() && rx!(r"^[ \t]*[.,;，。；]+[ \t]*$").is_match(after_close){
                    self.edit(end_val,row_end,"display_closing_punctuation","");
                    if first_row==last_row{self.display_whole_rows.insert(last_row);}
                    self.display_end_rows.insert(last_row);
                    end_val=row_end;
                }
                if self.options.strip_display_trailing_punctuation && end.is_some() && close_dollar_end>=a+4{
                    let inner_start=a+2;
                    let inner_end=close_dollar_end-2;
                    if inner_end>inner_start{
                        let inner=&self.text[inner_start..inner_end];
                        let mut cut=inner.trim_end().len();
                        for _ in 0..2{
                            if let Some(m)=rx!(r"\s*\\tag\*?\{[^{}]*\}\s*$").find(&inner[..cut]){cut=m.start();}
                            if let Some(m)=rx!(r"(?:\\end\{(?:aligned|align\*?|gathered|gather\*?|split|equation\*?)\}\s*)+$").find(&inner[..cut]){cut=m.start();}
                            cut=inner[..cut].trim_end().len();
                        }
                        if let Some(m)=rx!(r"\\\\\s*$").find(&inner[..cut]){cut=inner[..m.start()].trim_end().len();}
                        let body=&inner[..cut];
                        if let Some(ch)=body.chars().next_back(){
                            if matches!(ch,','|';'|'，'|'；'|'。'|'.'){
                                let p_start=cut-ch.len_utf8();
                                let escaped=syntax::escaped(body,p_start);
                                let keep_dot=ch=='.'&&(body.ends_with("..")||rx!(r"\\(?:left|right|middle)\s*\.$").is_match(body));
                                if !escaped && !keep_dot{
                                    self.edit(inner_start+p_start,inner_start+cut,"display_trailing_punctuation","");
                                }
                            }
                        }
                    }
                }
            }
            pos=self.protect(a,end_val,kind);
        }
        if links_only{return Ok(());}
        let spans=self.spans.clone();let mut cursor=0;
        self.normalize_section_anchors(&spans,&links);
        self.link_video_mentions(&spans, &links);
        let mut sections=SectionHeadings::default();
        let mut seen_headings = HashSet::new();
        let mut repeated_headings = HashSet::new();
        let check_wrapper_spaces=|edits:&mut Vec<Edit>,ga:usize,gb:usize|{
            if ga>=gb{return;}
            for m in rx!(r" +").find_iter(&text[ga..gb]){
                let sa=ga+m.start();let sb=ga+m.end();
                let Some((lc,lw))=visible_left_char(text,&spans,&links,sa)else{continue;};
                let Some((rc,rw))=visible_right_char(text,&spans,&links,sb)else{continue;};
                if (lw!=rw)&&!matches!(lc,' '|'\t')&&!matches!(rc,' '|'\t')&&((is_cjk(lc)&&is_latin_math(rc))||(is_latin_math(lc)&&is_cjk(rc))){
                    edits.push(Edit{a:sa,b:sb,rule:"cjk_space",after:String::new()});
                }
            }
        };
        for s in &spans{
            if cursor<s.a{
                self.prose(cursor,s.a)?;
                check_wrapper_spaces(&mut self.edits,cursor,s.a);
            }
            if s.kind=="literal" && rx!(r"^ {0,3}#{1,6}[ \t]+\S").is_match(&self.text[s.a..s.b]){
                if !self.options.preserve_source_language { self.heading_cjk_space(s.a,s.b)?; }
                let line=&self.text[s.a..s.b];
                let captures=rx!(r"^ {0,3}(#{1,6})[ \t]+(.+?)(?:[ \t]+#+)?[ \t]*$").captures(line).unwrap();
                let marks=captures.get(1).unwrap();
                let title=captures.get(2).unwrap();
                let (visible, _) = crate::validate::mask_comments(title.as_str(), None);
                let fragment = visible.trim();
                if !seen_headings.insert(fragment.to_owned()) {
                    repeated_headings.insert(fragment.to_owned());
                }
                if let Some((level, prefix_len, prefix)) = sections.correction(marks.as_str().len(), title.as_str()) {
                    if level != marks.as_str().len() {
                        self.edit(s.a + marks.start(), s.a + marks.end(), "section_heading_level", "#".repeat(level));
                    }
                    if prefix.as_str() != &title.as_str()[..prefix_len] {
                        let normalized = self.heading_renames.get(title.as_str())
                            .map_or(title.as_str(), String::as_str);
                        let (renamed, _) = crate::validate::mask_comments(&normalized[prefix_len..], None);
                        let target = format!("{prefix}{}", renamed.trim());
                        self.heading_renames.remove(title.as_str());
                        self.heading_renames.insert(fragment.to_owned(), target);
                        self.edit(s.a + title.start(), s.a + title.start() + prefix_len, "section_heading_number", prefix);
                    }
                }
            }else if s.kind=="table"{
                self.clean_rich_table_cjk_space(s.a,s.b)?;
            }
            cursor=s.b;
        }
        if cursor<text.len(){
            self.prose(cursor,text.len())?;
            check_wrapper_spaces(&mut self.edits,cursor,text.len());
        }
        self.heading_renames.retain(|title, _| !repeated_headings.contains(title));
        if !self.heading_renames.is_empty(){
            let renames=self.heading_renames.clone();
            for s in &spans{
                if s.kind!="link"||text[s.a..].starts_with("!["){continue;}
                if let Some(l)=links.get(&s.a){
                    if !l.image && l.href.starts_with('#') && !l.href.starts_with("#^"){
                        let decoded=percent_encoding::percent_decode_str(&l.href[1..]).decode_utf8_lossy();
                        if let Some(new_h)=renames.get(decoded.as_ref()){
                            if let Some((ds,de,angle))=syntax::image_destination_span(text,l){
                                let target = crate::render::fragment(new_h);
                                let target = if angle { target } else {
                                    target.replace(' ', "%20").replace('(', "%28").replace(')', "%29")
                                };
                                let encoded = format!("#{target}");
                                self.edit(ds,de,"heading_link_sync",encoded);
                            }
                        }
                    }
                }else if text[s.a..s.b].starts_with("[[#")&&text[s.a..s.b].ends_with("]]"){
                    let inner_start=s.a+3;
                    let inner_end=text[inner_start..s.b-2].find('|').map_or(s.b-2,|i|inner_start+i);
                    let decoded=percent_encoding::percent_decode_str(&text[inner_start..inner_end]).decode_utf8_lossy();
                    if let Some(new_h)=renames.get(decoded.as_ref()){
                        self.edit(inner_start,inner_end,"heading_link_sync",new_h.clone());
                    }
                }
            }
        }
        for(a,b)in labels{
            let s=&text[a..b];
            if !rx!(r"[\x60$\[\]<>\\/|]").is_match(s)&&!rx!(r"(?i)(?:https?://|www\.)[^\s<>]+").is_match(s)&&!rx!(r"(?i)\b10\.\d{4,9}/[^\s<>]+").is_match(s){self.prose(a,b)?;}
        }
        self.layout();Ok(())
    }
    fn layout(&mut self){
        let text=self.text;
        let mut protected=HashSet::new();let mut roles=HashMap::new();
        for s in &self.spans{
            let first=syntax::row_at(&self.rows,s.a);let last=syntax::row_at(&self.rows,s.b-1);
            if matches!(s.kind,"yaml"|"table"|"fence"|"display")||first!=last{
                protected.extend(first..=last);
                roles.insert(first,format!("{}_start",s.kind));roles.insert(last,format!("{}_end",s.kind));
                if first==last&&s.kind=="display"{
                    let whole=self.display_whole_rows.contains(&first)||syntax::whole(text,self.rows[first]).trim()==&text[s.a..s.b];
                    roles.insert(first,if whole{"display_whole"}else{"protected"}.into());
                }else if self.display_end_rows.contains(&last){
                    roles.insert(last,"display_end".into());
                }
            }
        }
        let occupied:Vec<_>=self.rows.iter().enumerate().filter(|(_,r)|!syntax::whole(text,**r).trim().is_empty()).map(|(i,_)|i).collect();
        let role=|i:usize|->String{
            if protected.contains(&i){return roles.get(&i).cloned().unwrap_or_else(||"protected".into());}
            let s=syntax::body(text,self.rows[i]);
            if rx!(r"^ {0,3}#[ \t]+\S").is_match(s){return "h1".into();}
            if rx!(r"^ {0,3}#{1,6}[ \t]+\S").is_match(s){return "heading".into();}
            if syntax::standalone_image(s){return "image".into();}
            if let Some(c)=rx!(r"(?i)^\^(fig|eq|tbl|tab)[-\w]*$").captures(s){return format!("anchor_{}",c.get(1).unwrap().as_str().to_lowercase());}
            if rx!(r"(?i)^\*\*(?:图|Fig(?:ure)?\.?)\s*[\w.-]*[：:.]").is_match(s){return "caption".into();}
            if s.starts_with([' ','\t','>','|']){"other".into()}else{"text".into()}
        };
        let mut roles:Vec<_>=occupied.iter().map(|i|role(*i)).collect();
        let ref_definitions:HashSet<_>=self.spans.iter().filter_map(|span|{
            rx!(r"^ {0,3}\[([1-9][0-9]{0,8})\]:").captures(&text[span.a..span.b]).map(|c|c[1].to_owned())
        }).collect();
        let mut in_references=false;
        let mut ordinal=0usize;
        for (j,&i) in occupied.iter().enumerate(){
            let line=syntax::body(text,self.rows[i]);
            if matches!(roles[j].as_str(),"heading"|"h1"){
                in_references=crate::validate::heading(line).is_some_and(|(_,title)| {
                    let (visible, _) = crate::validate::mask_comments(title, None);
                    crate::validate::bibliography_heading(visible.trim())
                });
                ordinal=0;
            }else if !protected.contains(&i)&&line.trim()=="---"{in_references=false;}
            else if in_references&&!protected.contains(&i){
                if let Some(c)=rx!(r"^( {0,3})\[([1-9][0-9]{0,8})\][ \t]+\S").captures(line){
                    let n=c.get(2).unwrap();let start=self.rows[i].start+n.start()-1;
                    ordinal=n.as_str().parse().unwrap_or(ordinal);
                    if ref_definitions.contains(n.as_str()){
                        // A shortcut link uses this label. Keep the original link and prepend its list number.
                        self.edit(start,start,"reference_list_marker",format!("{}. ",n.as_str()));
                    }else{self.edit(start,start+n.len()+2,"reference_list_marker",format!("{}.",n.as_str()));}
                    roles[j]="reference".into();
                }else if let Some((number,_))=crate::validate::entry(line){ordinal=number.parse().unwrap_or(ordinal);roles[j]="reference".into();}
                else if roles[j]=="text"&&crate::validate::anchor(line).is_some()&&crate::validate::whole_anchor(line).is_none()
                    && !line.starts_with(['<','`','%','$','!','^'])&& !rx!(r"^\[[^\]]+\]:").is_match(line){
                    ordinal=ordinal.saturating_add(1);
                    self.edit(self.rows[i].start,self.rows[i].start,"reference_list_marker",format!("{ordinal}. "));
                    roles[j]="reference".into();
                }
            }
        }
        // Only act on an unambiguous title/author/affiliation/section sequence.
        if let Some(title_index) = roles.iter().position(|role| role == "h1") {
            let section_index = (title_index + 1..roles.len()).find(|&j| roles[j] == "heading");
            if let Some(section_index) = section_index {
                let item = |j: usize| syntax::body(text, self.rows[occupied[j]]);
                let affiliation = rx!(r"^\s*\$\{\}\^\{[A-Za-z0-9]+\}\$");
                let author_index = (title_index + 1..section_index).find(|&j| {
                    !protected.contains(&occupied[j])
                        && (item(j).contains("](mailto:") || item(j).contains("${}^{"))
                        && !affiliation.is_match(item(j))
                });
                if let Some(author_index) = author_index {
                    let mut first_meta = author_index + 1;
                    while first_meta < section_index && affiliation.is_match(item(first_meta)) {
                        first_meta += 1;
                    }
                    if first_meta > author_index + 1 && first_meta < section_index
                        && (first_meta..section_index).all(|j|
                            !protected.contains(&occupied[j]) && matches!(roles[j].as_str(), "text" | "other")
                            && !rx!(r"^(?:[<|`]|(?:[-+*]|[0-9]+[.)])[ \t]|[-*_]{3,}[ \t]*$)").is_match(item(j).trim_start())
                        )
                    {
                        let start = self.rows[occupied[first_meta]].start;
                        let end = self.rows[occupied[section_index - 1]].body_end;
                        let eol = &text[self.rows[occupied[first_meta]].body_end..self.rows[occupied[first_meta]].end];
                        let metadata = (first_meta..section_index).filter_map(|j| {
                            let line = item(j);
                            if crate::tex_source::redundant_correspondence(line, item(author_index)) {
                                None
                            } else if line.trim_start().starts_with('>') {
                                Some(line.to_owned())
                            } else {
                                Some(format!("> {}", line.trim()))
                            }
                        }).collect::<Vec<_>>().join(eol);
                        if metadata != text[start..end] {
                            self.edit(start, end, "header_metadata", metadata);
                        }
                    }
                }
            }
        }
        let author=rx!(r"(?i)^(?:\*\*)?(?:作者|Authors?)\s*[:：]|\(mailto:|\$\{\}\^");
        let title=rx!(r"^(?:\*\*)?(?:中译名|中文译名|中文题名|译名|中文标题|译题)\s*[:：]");
        if self.options.preserve_source_language || self.options.translated_footer {
            if let Some(&last) = occupied.last().filter(|i| !protected.contains(i)) {
                let row = self.rows[last];
                if let Some(label) = rx!(r"^ {0,3}##[ \t]+\[(Zotero ?原条目|Zotero Item)\]\(zotero://select/[^\s)]+\)\s*$")
                    .captures(syntax::body(text, row)).and_then(|m| m.get(1))
                {
                    let expected = zotero_footer_label(self.options.translated_footer);
                    if label.as_str() != expected {
                        self.edit(row.start + label.start(), row.start + label.end(), "zotero_footer_label", expected);
                    }
                }
            }
        }
        for j in 0..occupied.len().saturating_sub(1){
            let i=occupied[j];let k=occupied[j+1];
            let mut left=roles[j].as_str();let mut right=roles[j+1].as_str();
            if protected.contains(&i)&&!(left.ends_with("_end")||left.ends_with("_whole"))||protected.contains(&k)&&!(right.ends_with("_start")||right.ends_with("_whole")){continue;}
            if right=="text"&&left=="image"&&roles.get(j+2).is_some_and(|r|r=="anchor_fig")&&figures::bold_label(syntax::body(text,self.rows[k]).trim()){right="caption";}
            if left=="text"&&right=="anchor_fig"&&j>0&&roles[j-1]=="image"&&figures::bold_label(syntax::body(text,self.rows[i]).trim()){left="caption";}
            if left=="image"&&matches!(right,"image"|"caption"){
                let raw=syntax::body(text,self.rows[i]);let stripped=raw.trim_end_matches([' ','\t']);
                if !stripped.ends_with('\\')&&raw!=format!("{stripped}  "){self.edit(self.rows[i].start+stripped.len(),self.rows[i].body_end,"image_hard_break","  ");}
            }
            let left_line=syntax::body(text,self.rows[i]);
            let right_line=syntax::body(text,self.rows[k]);
            let eol=&text[self.rows[i].body_end..self.rows[i].end];
            if right=="heading"&&j+2==occupied.len()&&rx!(r"^ {0,3}##[ \t]+(?:(?:Zotero ?原条目|Zotero Item)|\[(?:Zotero ?原条目|Zotero Item)\]\(zotero://select/[^\s)]+\))[ \t]*#*[ \t]*$").is_match(right_line)
                &&(left_line.trim()!="---"||protected.contains(&i)){
                self.edit(self.rows[i].end,self.rows[k].start,"zotero_separator",format!("{eol}---{eol}{eol}"));
                continue;
            }
            let blank=if left=="heading"&&right=="heading"&&crate::validate::direct_subheading(left_line,right_line){Some(false)}
                else if right=="reference"&&matches!(left,"heading"|"reference"){Some(false)}
                else if matches!(right,"heading"|"h1")||left.starts_with("anchor_"){Some(true)}
                else if left=="h1"&&right=="text"{
                    let line=syntax::whole(text,self.rows[k]);
                    if title.is_match(line){Some(false)}else if author.is_match(line){Some(true)}
                    else if j+2<occupied.len()&&author.is_match(syntax::whole(text,self.rows[occupied[j+2]]))&&rx!(r"[\u{3400}-\u{9fff}]").is_match(line){Some(false)}
                    else{self.issue("AMBIGUOUS_HEADER",self.rows[k].start,"题名之后行的角色不明，保留间距。","review");None}
                }
                else if left=="text"&&right=="text"&&j>0&&roles[j-1]=="h1"&&author.is_match(syntax::whole(text,self.rows[k])){Some(true)}
                else if left=="image"&&matches!(right,"image"|"caption")||matches!((left,right),("caption","anchor_fig")|("display_end","anchor_eq")|("display_whole","anchor_eq")|("table_end","anchor_tab")|("table_end","anchor_tbl")){Some(false)}
                else if matches!(right,"image"|"display_start"|"display_whole")||matches!(left,"display_end"|"display_whole"){Some(true)}
                else if left=="heading"&&right=="text"{Some(false)}else{None};
            if let Some(blank)=blank{
                if let Some(eol)=rx!(r"\r\n|\r|\n").find(syntax::whole(text,self.rows[i])){
                    self.edit(self.rows[i].end,self.rows[k].start,"block_spacing",if blank{eol.as_str()}else{""});
                }
            }
        }
    }
    fn finish(mut self)->(String,Vec<Value>,Vec<Value>){
        if self.options.preserve_source_language{
            self.edits.retain(|e| !matches!(e.rule,"cjk_space"|"table_cjk_space"|"dash"|"quantity"|"split_quantity"|"split_percent"|"display_trailing_punctuation"|"display_closing_punctuation"));
        } else if self.options.preserve_math {
            self.edits.retain(|e| !matches!(e.rule,"display_trailing_punctuation"|"display_closing_punctuation"));
        }
        self.edits.sort_by(|a,b|a.a.cmp(&b.a).then(b.b.cmp(&a.b)));
        let mut output=String::with_capacity(self.text.len());let mut changes=Vec::new();let mut cursor=0;let mut shift=0isize;let mut line=1usize;let mut column=1usize;
        for e in self.edits{
            if e.a<cursor||self.text[e.a..e.b]==e.after{continue;}
            let untouched=&self.text[cursor..e.a];advance(&mut line,&mut column,untouched);
            output.push_str(untouched);output.push_str(&e.after);
            let a=self.offsets.index(e.a);let b=self.offsets.index(e.b);
            let stage=if matches!(e.rule,"split_percent"|"split_quantity"|"quantity"|"display_closing_punctuation"|"display_trailing_punctuation"){"math_formatting"}
                else if matches!(e.rule,"block_spacing"|"cjk_space"|"image_hard_break"|"table_cjk_space"|"line_ending"){"whitespace_formatting"}
                else if e.rule=="table_yaml_wrapper"{"tables"}
                else if matches!(e.rule,"heading_link_sync"|"section_anchor"|"section_anchor_link"|"object_link_tilde"|"supplement_video_link"){"internal_links"}
                else if matches!(e.rule,"section_heading_level"|"section_heading_number"){"body_structure"}else{"punctuation_formatting"};
            changes.push(json!({"start":a as isize+shift,"end":b as isize+shift,"before":&self.text[e.a..e.b],"after":e.after,
                "line":line,"column":column,"stage":stage,"rule":e.rule}));
            advance(&mut line,&mut column,&e.after);
            shift+=e.after.chars().count() as isize-(b-a) as isize;cursor=e.b;
        }
        output.push_str(&self.text[cursor..]);(output,changes,self.issues)
    }
}
fn advance(line:&mut usize,column:&mut usize,s:&str){
    let mut last=None;
    for m in rx!(r"\r\n|\r|\n").find_iter(s){*line+=1;last=Some(m.end());}
    if let Some(end)=last{*column=1+s[end..].chars().count();}else{*column+=s.chars().count();}
}
fn pass_line_endings(text:&str)->(String,Vec<Value>){
    let mut out=String::with_capacity(text.len());
    let mut changes=Vec::new();
    let mut line=1usize;let mut col=1usize;let mut shift=0isize;let mut cp=0usize;
    let mut plain_start=0usize;
    let mut it=text.char_indices().peekable();
    while let Some((i,ch))=it.next(){
        if ch=='\r'{
            let mut end=i+1;
            let before=if it.peek().is_some_and(|(_,c)|*c=='\n'){it.next();end+=1;"\r\n"}else{"\r"};
            let untouched=&text[plain_start..i];
            cp+=untouched.chars().count();
            advance(&mut line,&mut col,untouched);
            out.push_str(untouched);
            out.push('\n');
            let blen=before.chars().count();
            changes.push(json!({
                "start":cp as isize+shift,"end":(cp+blen) as isize+shift,
                "before":before,"after":"\n","line":line,"column":col,
                "stage":"whitespace_formatting","rule":"line_ending"
            }));
            advance(&mut line,&mut col,"\n");
            cp+=blen;
            shift+=1isize-blen as isize;
            plain_start=end;
        }
    }
    out.push_str(&text[plain_start..]);
    (out,changes)
}
pub(crate) fn object_tilde_lines(text:&str)->Result<Vec<usize>>{
    let mut pass=Pass::new(text,Options::default());
    pass.scan(true)?;
    let mut newlines=text.match_indices('\n').map(|(offset,_)|offset).peekable();
    let mut line=1;
    Ok(pass.edits.iter().filter(|e|e.rule=="object_link_tilde").map(|e|{
        while newlines.next_if(|offset|*offset<e.a).is_some(){line+=1;}
        line
    }).collect())
}
fn pass(text:&str,options:Options)->Result<(String,Vec<Value>,Vec<Value>)>{let mut pass=Pass::new(text,options);pass.scan(false)?;Ok(pass.finish())}
fn stable(text:&str,options:Options)->Result<(String,Vec<Value>,Vec<Value>,bool)>{
    let owned;
    let mut prefix_changes=Vec::new();
    let work=if options.normalize_line_endings&&text.contains('\r'){
        let (lf,cr_edits)=pass_line_endings(text);
        owned=lf;
        prefix_changes=cr_edits;
        owned.as_str()
    }else{text};
    let(mut candidate,mut changes,mut issues)=pass(work,options)?;
    if candidate==work&&changes.is_empty(){
        prefix_changes.extend(changes);
        return Ok((candidate,prefix_changes,issues,true));
    }
    if !prefix_changes.is_empty(){
        prefix_changes.extend(changes);
        changes=prefix_changes;
    }
    for _ in 0..3{
        let(verified,more,_)=pass(&candidate,options)?;
        if verified==candidate{return Ok((candidate,changes,issues,more.is_empty()));}
        changes.extend(more);candidate=verified;
    }
    issues.push(json!({"code":"INTERACTING_RULES","line":1,"start":0,"message":"规则互相影响，保留整份输入。"}));
    Ok((text.into(),vec![],issues,false))
}
pub fn normalize(text:&str)->Result<Value>{
    normalize_with_options(text,Options::default())
}
pub fn normalize_with_options(text:&str,options:Options)->Result<Value>{
    Ok(normalize_with_replay_proof(text,options)?.0)
}
pub(crate) fn normalize_with_replay_proof(text:&str,options:Options)->Result<(Value,bool)>{
    let(candidate,changes,unresolved,known_fixed)=stable(text,options)?;
    // The last pass already proved that a verified fixed point needs no edits.
    // Keep a separate probe for the exceptional interaction/zero-net-edit case.
    let (idempotent,empty_replay)=if known_fixed {(true,true)}else{
        let(verified,replay_changes,_,_)=stable(&candidate,options)?;
        (candidate==verified,replay_changes.is_empty())
    };
    let report=json!({"schema_version":1,"engine":"normalize_note","text":candidate,"changes":changes,"unresolved":unresolved,
        "input_sha256":files::digest(text.as_bytes()),"output_sha256":files::digest(candidate.as_bytes()),
        "idempotent":idempotent,"source_fidelity":"not_assessed"});
    Ok((report,idempotent&&empty_replay))
}
pub fn normalize_file(source:&Path,destination:&Path)->Result<Value>{
    ensure!(files::canonical(source)?!=dunce::canonicalize(destination).unwrap_or_else(|_|destination.to_path_buf()),"use a new candidate path");
    ensure!(fs::symlink_metadata(destination).is_err_and(|e|e.kind()==std::io::ErrorKind::NotFound),"destination already exists or is not accessible");
    let text=fs::read_to_string(source)?;
    let report=normalize(&text)?;
    ensure!(report["idempotent"]==true,"normalization did not reach a verified fixed point");
    let payload=report["text"].as_str().context("missing normalized text")?.as_bytes();
    let parent=destination.parent().filter(|p|!p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let mut temporary=tempfile::NamedTempFile::new_in(parent)?;
    temporary.write_all(payload)?;temporary.as_file().sync_all()?;
    temporary.persist_noclobber(destination)?;
    ensure!(fs::read(destination)?==payload,"normalization readback mismatch");
    Ok(report)
}

#[cfg(test)]
mod tests{
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn numbers_source_tail_and_rewrites_heading_link() {
        let mut note = (1..=7).map(|n| format!("## {n} Body\nParagraph.\n\n")).collect::<String>();
        note.push_str("## Code Availability\nPublic.\n\n## AI Usage Statement\nNone.\n\n## References\n1. Item. ^ref-1\n\n[Code](<#Code Availability>)\n");
        let report=normalize_with_options(&note,Options{preserve_source_language:true,..Options::default()}).unwrap();
        let text=report["text"].as_str().unwrap();
        for expected in ["## 8 Code Availability","## 9 AI Usage Statement","## 10 References","[Code](<#8 Code Availability>)"] {
            assert!(text.contains(expected),"{text}");
        }
        assert_eq!(report["idempotent"],true);
    }

    #[test]
    fn appendix_heading_variants_keep_continuous_numbering() {
        for title in ["Appendix", "Appendices", "Appendix: Proof", "Appendices — Proofs"] {
            let mut sections = SectionHeadings::default();
            assert_eq!(sections.correction(2, "1 Introduction"), None);
            assert_eq!(sections.correction(2, title), Some((2, 0, "2 ".into())));
            assert_eq!(sections.correction(3, "Data availability"), Some((2, 0, "3 ".into())));
            assert_eq!(sections.correction(2, "References"), Some((2, 0, "4 ".into())));
        }
    }

    #[test]
    fn folds_skipped_levels_without_inventing_parents_or_losing_year_titles() {
        let note = concat!(
            "#### 2024 field campaign\n\n###### Stations\n\n",
            "[campaign](<#2024 field campaign>), [[#Stations|stations]].\n"
        );
        let expected = concat!(
            "## 1 2024 field campaign\n### 1.1 Stations\n",
            "[campaign](<#1 2024 field campaign>), [[#1.1 Stations|stations]].\n"
        );
        let findings = crate::validate::validate_note(note);
        assert_eq!(findings.iter().filter(|finding| finding.code == "HEADING_SECTION_NUMBER").count(), 2);
        let fixed = normalize(note).unwrap();
        assert_eq!(fixed["text"], expected);
        assert_eq!(normalize(expected).unwrap()["changes"], json!([]));
        assert!(!crate::validate::validate_note(expected).iter()
            .any(|finding| finding.code == "HEADING_SECTION_NUMBER"));
    }

    #[test]
    fn rhode_sections_number_both_editions_and_retarget_fragments() {
        for (abstract_title, introduction, appendix, availability, references, supplement) in [
            ("Abstract", "Introduction", "Appendix A Ray tracing sensitivity on wave parameter uncertainties",
                "Data availability", "References", "Supplementary material"),
            ("摘要", "引言", "附录A 射线追踪对波动参数不确定性的敏感性",
                "数据可用性", "参考文献", "补充材料"),
        ] {
            let note = format!(concat!(
                "# Identifying orographic gravity waves in 3D observations via backward ray tracing\n",
                "\n## 1 {}\nSummary.\n\n## 1 {}\n",
                "See [appendix](<#{}>) and [[#{}|data]].\n",
                "\n## {}\n\n### A.1 Input\n\n#### Setup\n",
                "\n### {}\nData.\n\n## 2 {}\n1. Item. ^ref-1\n",
                "\n## {}\n\n### {}\n1. Supporting item. ^sref-1\n",
                "\n```md\n## Fake section\n```\n",
                "\n---\n\n## [Zotero Item](zotero://select/library/items/4GPLBBA5)\n"
            ), abstract_title, introduction, appendix, availability, appendix,
                availability, references, supplement, references);
            let original_findings = crate::validate::validate_note(&note);
            assert!(original_findings.iter().any(|finding| finding.code == "HEADING_SECTION_NUMBER"));
            let options = Options { preserve_source_language: true, ..Options::default() };
            let normalized = normalize_with_options(&note, options).unwrap();
            let output = normalized["text"].as_str().unwrap();
            for expected in [
                format!("## {abstract_title}"), format!("## 1 {introduction}"),
                format!("## 2 {appendix}"), "### 2.1 A.1 Input".into(),
                "#### 2.1.1 Setup".into(), format!("## 3 {availability}"),
                format!("## 4 {references}"), format!("## 5 {supplement}"),
                format!("### 5.1 {references}"), format!("[appendix](<#2 {appendix}>)"),
                format!("[[#3 {availability}|data]]"), "```md\n## Fake section\n```".into(),
                "## [Zotero Item](zotero://select/library/items/4GPLBBA5)".into()
            ] {
                assert!(output.contains(&expected), "{expected}: {output}");
            }
            assert!(!crate::validate::validate_note(output).iter()
                .any(|finding| finding.code == "HEADING_SECTION_NUMBER"));
            assert_eq!(normalize_with_options(output, options).unwrap()["changes"], json!([]));
        }
    }

    #[test]
    fn supplements_link_only_to_unique_video_objects() {
        let note = concat!(
            "The [Video Supplement S1](<#^mov-s1>) shows snapshots of the video supplement.\n\n",
            "[补充视频S1](<#^mov-s1>)给出视频截图。\n\n",
            "Video Supplement S1 and Video Supplement S2 show the video supplement.\n\n",
            "[Video Supplement S1](<#^mov-s1>) and\nVideo Supplement S2 show the supplementary video.\n\n",
            "Video Supplement S1\nshows a close-up of the video supplement.\n\n",
            "The video supplement is discussed elsewhere.\n\n",
            "`Video Supplement S1`\n\n",
            "![[attachments/s1.mp4]] ^mov-s1\n\n",
            "![[attachments/s2.mp4]]\n\n^mov-s2\n\n",
            "## References\n\n1. Video Supplement S1. ^ref-1\n\n",
            "### Journal articles\n\n2. Video Supplement S2. ^ref-2\n\n",
            "## Supplementary material\n\nSee Video Supplement S2.\n",
        );
        let report = normalize(note).unwrap();
        let linked = report["text"].as_str().unwrap();
        assert!(linked.contains("snapshots of [the video supplement](<#^mov-s1>)"));
        assert!(linked.contains("[视频截图](<#^mov-s1>)"));
        assert!(linked.contains("[Video Supplement S1](<#^mov-s1>) and [Video Supplement S2](<#^mov-s2>) show the video supplement"));
        assert!(linked.contains("[Video Supplement S2](<#^mov-s2>) show the supplementary video."));
        assert!(linked.contains("shows a close-up of [the video supplement](<#^mov-s1>)."));
        assert!(linked.contains("The video supplement is discussed elsewhere."));
        assert!(linked.contains("`Video Supplement S1`"));
        assert!(linked.contains("1. Video Supplement S1. ^ref-1"));
        assert!(linked.contains("2. Video Supplement S2. ^ref-2"));
        assert!(linked.contains("See [Video Supplement S2](<#^mov-s2>)."));
        assert_eq!(normalize(linked).unwrap()["text"], linked);
    }

    #[test]
    fn promotes_back_matter_and_fixes_section_anchors_without_collisions() {
        let note="## 1 引言\n\n### 1.1 子节\n^sec-1.1\n\n[小节](<#^sec-1%2E1>)及[[#^sec-1.1|小节]]。\n\n## 附录A：附录正文\n\n### A.1 内部标题\n附录内容。\n\n### 数据可用性\n公开。\n\n### 补充视频\n![[supplement.mp4]]\n";
        let report=normalize(note).unwrap();
        let text=report["text"].as_str().unwrap();
        for expected in ["### 1.1 子节","^sec-1-1","[小节](<#^sec-1-1>)","[[#^sec-1-1|小节]]","### 2.1 A.1 内部标题","\n## 3 数据可用性","\n## 4 补充视频"] {
            assert!(text.contains(expected),"{text}");
        }
        assert_eq!(report["idempotent"],true);
        let duplicate=normalize(&format!("{note}\n^sec-1-1\n")).unwrap();
        assert!(duplicate["unresolved"].as_array().unwrap().iter().any(|finding|finding["code"]=="SECTION_ANCHOR_COLLISION"));
        assert!(duplicate["text"].as_str().unwrap().contains("^sec-1.1"));
    }

    #[test]
    fn bold_metadata_and_legacy_footer_preserve_document_structure() {
        let header = "# Paper\n\n[Ada](mailto:a@example.org)${}^{1,\\ast}$\n\n${}^{1}$Institute\n\n";
        let note = format!("{header}**Corresponding author:** [a@example.org](mailto:a@example.org)\n\n**Received:** June 2020\n\n## Abstract\nBody\n");
        let normalized = normalize(&note).unwrap();
        let text = normalized["text"].as_str().unwrap();
        assert!(!text.contains("Corresponding author"));
        assert!(text.contains("> **Received:** June 2020"));
        assert_eq!(normalize(text).unwrap()["text"], text);
        let list = format!("{header}* Keep as list\n\n## Abstract\nBody\n");
        assert!(normalize(&list).unwrap()["text"].as_str().unwrap().contains("\n* Keep as list\n"));
        let note = "# Paper\n\nBody.\n\n  ## [Zotero 原条目](zotero://select/library/items/ABC12345)\n";
        assert!(normalize(note).unwrap()["text"].as_str().unwrap().contains("\n---\n\n  ## [Zotero原条目]"));
        let tab_note = note.replace("## [", "##\t[");
        let tab = normalize(&tab_note).unwrap();
        assert!(tab["text"].as_str().unwrap().contains("\n---\n\n  ##\t[Zotero原条目]"));
        let source = normalize_with_options(note, Options {preserve_source_language:true,..Options::default()}).unwrap();
        assert!(source["text"].as_str().unwrap().contains("\n---\n\n  ## [Zotero Item](zotero://select/library/items/ABC12345)"));
        assert!(crate::inventory::inspect(note).unwrap().events.values().flatten().any(|(kind, _)| *kind == "zotero_link"));
    }

    #[test]
    fn kk02_season_before_section_link_preserves_destination() {
        let note="## 5 波源归因\n2019/20年冬季重复了[第5节](<#5 波源归因>)。见[原图](<文献/图 件/a b.png>)。\n";
        let normalized=normalize(note).unwrap();
        let links=crate::syntax::scan_links(normalized["text"].as_str().unwrap());
        assert!(links.iter().any(|link|link.href=="#1 波源归因"));
        assert!(links.iter().any(|link|link.href=="文献/图 件/a b.png"));
        let note="2019/20年![图](<文献/图 件/图[1].png>) 和 2019/20年![[文献/图 件/图二.png]]";
        let result=normalize(note).unwrap();
        let text=result["text"].as_str().unwrap();
        assert!(text.contains("![图](<文献/图 件/图[1].png>)"));
        assert!(text.contains("![[文献/图 件/图二.png]]"));
    }

    #[test]
    fn paper_layout_keeps_source_numbers_protected_text_and_links(){
        let protected="```md\n### Heading\n\n#### Inside\n[2] 10.9999/code\n```";
        let input=format!("## Parent\n\n### Child\n\n#### Detail\n\n##### Next\n\n###### Last\n#### Sibling\n{protected}\n\n## 10 参考文献\n\n[13] A. 10.3934/fods.2026025. ^old-42\n\n14. B. (10.1000/x(y)). `[2] 10.9999/raw` ^ref-14\n\n## [Zotero原条目](zotero://select/library/items/ABCD1234)\n");
        let input=input.replace('\n',"\r\n");
        let result=normalize(&input).unwrap();
        let out=result["text"].as_str().unwrap();
        assert!(out.contains("## 1 Parent\r\n### 1.1 Child\r\n#### 1.1.1 Detail\r\n##### 1.1.1.1 Next\r\n###### 1.1.1.1.1 Last\r\n\r\n#### 1.1.2 Sibling"),"{out}");
        assert!(out.contains(&protected.replace('\n',"\r\n")));
        assert!(out.contains("参考文献\r\n13. A. [10.3934/fods.2026025](https://doi.org/10.3934/fods.2026025). ^old-42\r\n14. B. ([10.1000/x(y)](https://doi.org/10.1000/x(y))). `[2] 10.9999/raw` ^ref-14\r\n\r\n---\r\n\r\n## [Zotero原条目]"),"{out}");
        assert_eq!(normalize(out).unwrap()["changes"],json!([]));
        let prompts=crate::presentation::lint(out).unwrap();
        assert!(prompts.iter().all(|p|!matches!(p.code,"PARENT_CHILD_HEADING_GAP"|"HEADING_GAP_MISSING"|"ZOTERO_SEPARATOR_MISSING"|"NAKED_DOI")),"{prompts:?}");
    }

    #[test]
    fn bibliography_keeps_existing_reference_links_and_doi_boundaries(){
        let input="[2]: old.md\n\n正文 [2] 10.1234/prose。\n\n## References\n\n[2] Author and Co. ^old-id\n\n[Name](https://example.com) et al. ^ref-3\n\n## Appendix\n\n[4] normal paragraph\n\n<!-- 10.1234/comment -->\n\n$$10.1234/math$$\n\n[DOI](https://dx.doi.org/10.1234/old)\n";
        let r=normalize(input).unwrap();let text=r["text"].as_str().unwrap();
        assert!(text.contains("正文 [2] [10.1234/prose](https://doi.org/10.1234/prose)。"));
        assert!(text.contains("## 1 References\n2. [2] Author and Co. ^old-id\n3. [Name](https://example.com) et al. ^ref-3"));
        assert!(text.contains("## 2 Appendix\n[4] normal paragraph"));
        for preserved in ["[2]: old.md","<!-- 10.1234/comment -->","$$10.1234/math$$","[DOI](https://dx.doi.org/10.1234/old)"]{assert!(text.contains(preserved));}
        assert_eq!(normalize(text).unwrap()["changes"],json!([]));
    }

    #[test]
    fn citation_brackets_heading_cjk_wrapper_spaces_and_display_punct(){
        let input=concat!(
            "### 2.1 Mayer 路径同调与 A 操作\n",
            "结果参见 <sup>\\[[22](<#^ref-22>)\\]</sup> 之后，另有 **粗体**。\n",
            "采用 [BERT](#ref-1) 模型与 <sup>[22](#ref-22)</sup> 方法，且 <sup>[$2$](#eq-1)</sup> 成立。\n\n",
            "> > 引用 [BERT](#ref-1) 模型\n",
            "> 其长度为 5 m。\n\n",
            "$$\nx = 1,\n$$.\n"
        );
        let res=normalize(input).unwrap();
        let out=res["text"].as_str().unwrap();
        assert!(out.contains("## 1 Mayer路径同调与A操作\n"),"{out}");
        assert!(out.contains("采用[BERT](#ref-1)模型与<sup>[22](#ref-22)</sup>方法，且<sup>[$2$](#eq-1)</sup>成立。"),"{out}");
        assert!(out.contains("> 其长度为 5 m。"),"{out}");
        assert!(out.contains("$$\nx = 1,\n$$\n"),"{out}");
        assert!(!out.contains("$$."),"{out}");
        assert!(res["unresolved"].as_array().unwrap().is_empty(),"{res}");

        let opted=normalize_with_options("$$\nx = 1,\n$$.\n",Options{strip_display_trailing_punctuation:true,..Options::default()}).unwrap();
        assert_eq!(opted["text"].as_str().unwrap(),"$$\nx = 1\n$$\n");
        assert_eq!(normalize("[持续60 min](https://x/a(b)—c) [[图—1|值25%]]").unwrap()["text"],r"[持续$60\,\mathrm{min}$](https://x/a(b)—c) [[图—1|值$25\%$]]");
    }

    #[test]
    fn heading_link_sync_table_cjk_space_and_quantity_filter(){
        let md=concat!(
            "## 4 持久 Mayer 路径同调\n\n",
            "见 [第4节](<#4 持久 Mayer 路径同调>)、",
            "[编码链接](#4%20%E6%8C%81%E4%B9%85%20Mayer%20%E8%B7%AF%E5%BE%84%E5%90%8C%E8%B0%83) 与 ",
            "[[#4 持久 Mayer 路径同调|别名]]。\n\n",
            "```rich-table\n",
            "---\nversion: 2\nid: tbl-1\n",
            "columns:\n",
            "  - id: c_000001\n",
            "    name: Foo 条目\n",
            "rows:\n",
            "  - id: r_000001\n",
            "    cells:\n",
            "      c_000001: 值 A 与 B 对比\n---\n",
            "```\n\n",
            "在第2节与图3中，2024年N=3（UTC时间）下测量了 5–7 km。\n"
        );
        let res=normalize(md).unwrap();
        let out=res["text"].as_str().unwrap();
        assert!(out.contains("## 1 持久Mayer路径同调\n"),"{out}");
        assert!(out.contains("[第4节](<#1 持久Mayer路径同调>)"),"{out}");
        assert!(out.contains("[编码链接](#1%20持久Mayer路径同调)"),"{out}");
        assert!(out.contains("[[#1 持久Mayer路径同调|别名]]"),"{out}");
        assert!(out.contains("name: Foo条目"),"{out}");
        assert!(out.contains("c_000001: 值A与B对比"),"{out}");
        let ambig:Vec<_>=res["unresolved"].as_array().unwrap().iter().filter(|r|r["code"]=="AMBIGUOUS_QUANTITY").collect();
        assert_eq!(ambig.len(),1,"only 5-7 km should remain ambiguous: {ambig:?}");
    }

    #[test]
    fn wraps_only_single_legacy_tables_and_preserves_source(){
        for body in [
            "# keep comment\r\nversion: 2\r\nlocked: true\r\ntheme: grid\r\ncolumns: [a]\r\nrows: [b]\r\n",
            "{\"version\":3,\"sheets\":[{\"locked\":true,\"theme\":\"grid\",\"columns\":[1],\"rows\":[2]}]}\r\n",
        ]{
            let note=format!("```rich-table\r\n{body}```\r\n^tbl-1\r\n");
            let expected=format!("```rich-table\r\n---\r\n{body}---\r\n```\r\n^tbl-1\r\n");
            let report=normalize(&note).unwrap();
            assert_eq!(report["text"],expected);
            assert_eq!(normalize(&expected).unwrap()["changes"],json!([]));
        }
        for body in ["---\nversion: 2\n","version: 2\n---\n","version: 2\n...\n",
                     "version: 2\n---\nversion: 3\n","---\nversion: 2\n---\nversion: 3\n---\n"]{
            let note=format!("```rich-table\n{body}```\n^tbl-1\n");
            assert_eq!(normalize(&note).unwrap()["text"],note);
            assert!(crate::validate::validate_note(&note).iter().any(|f|f.code=="TABLE_YAML_WRAPPER"));
        }
        let unclosed="```rich-table\nversion: 2\nrows: []\n";
        assert_eq!(normalize(unclosed).unwrap()["text"],unclosed);
    }

    #[test]
    fn object_tildes_use_only_visible_local_links(){
        let good="第~[2](<#2 标题>)、定理~[1](#^thm-1)、图~[[#^fig-1|1]]";
        let keep=r"定理\~[1](#^thm-1)、图~~[1](#^fig-1)、图~[1](other.md#^x)、1~[2](#abc)、`图~[1](#x)`、$图~[1](#x)$";
        let note=format!("{good}\n\n{keep}\n\n```text\n图~[1](#x)\n```");
        let out=normalize(&note).unwrap();
        let candidate=out["text"].as_str().unwrap();
        assert!(candidate.contains(&good.replace('~',"")));
        assert!(candidate.contains(keep));
        assert!(candidate.contains("```text\n图~[1](#x)\n```"));
        assert_eq!(object_tilde_lines(&note).unwrap(),vec![1,1,1]);
        assert!(object_tilde_lines(candidate).unwrap().is_empty());
        assert_eq!(normalize(candidate).unwrap()["changes"],json!([]));
    }

    #[test]
    fn complex_table_scalars_keep_semantics_when_wrapping(){
        let body=concat!(
            "version: 2\n# 前置\u{2028}# 注释\r# 后续\n",
            "defaults: &base {title: '例 A''s'}\n<<: *base\n",
            "columns: [{id: 'group:a', name: '列 B'}]\n",
            "rows:\n- cells:\n    'group:a': >-\n      表 C\n      内容\n",
            "footer: \"公式 D 和 $\\\\alpha$\"\n",
        );
        let note=format!("```rich-table\n{body}```\n^tbl-1\n");
        let result=normalize(&note).unwrap();
        let candidate=result["text"].as_str().unwrap();
        let inspected=crate::validate::inspect(candidate);
        let data=crate::validate::rich_payload(&inspected.table_records[0].content);
        let value=crate::yaml_nodes::load(&data).unwrap().value;
        assert_eq!(value["defaults"]["title"],"例 A's");
        assert_eq!(value["title"],"例A's");
        assert_eq!(value["columns"][0]["name"],"列B");
        assert_eq!(value["rows"][0]["cells"]["group:a"],"表C内容");
        assert_eq!(value["footer"],r"公式D和$\alpha$");
        assert!(!inspected.findings.iter().any(|f|f.code=="TABLE_YAML_WRAPPER"));
        assert_eq!(normalize(candidate).unwrap()["changes"],json!([]));

        let json_note="```rich-table\n{\"version\":3,\"sheets\":[{\"title\":\"例 A\"}]}\n```\n^tbl-1\n";
        assert!(normalize(json_note).unwrap()["text"].as_str().unwrap().contains("\"title\":\"例A\""));
    }

    #[test]
    fn malformed_tables_and_object_links_stay_visible_to_the_right_diagnostic(){
        let broken="```rich-table\nversion: 2\nrows: [\n```\n^tbl-1\n";
        let result=normalize(broken).unwrap();
        assert_eq!(result["text"],broken);
        assert!(result["unresolved"].as_array().unwrap().iter().any(|r|r["code"]=="TABLE_YAML"));
        assert!(crate::validate::validate_note(broken).iter().any(|f|f.code=="TABLE_YAML"));
        for broken in ["图~[[#bad [[#ok]]", "图~[[#bad[embedded]|name]]", "图~[[#bad\nname]]",
                       "图~[text](#open", "图~[[#bad|[x]]](#unclosed"]{
            assert_eq!(normalize(broken).unwrap()["text"],broken);
            assert!(!crate::validate::validate_note(broken).iter().any(|f|f.code=="OBJECT_LINK_TILDE"));
        }
        let note="首行。\r\n图~[1](#^fig-1)";
        let findings=crate::validate::validate_note(note);
        assert!(findings.iter().any(|f|f.code=="OBJECT_LINK_TILDE"&&f.line==2));
        let result=normalize(note).unwrap();
        assert!(!crate::validate::validate_note(result["text"].as_str().unwrap()).iter().any(|f|f.code=="OBJECT_LINK_TILDE"));
    }

    #[test]
    fn table_wrap_uses_exact_markdown_line_boundaries(){
        for (open_eol,inner_eol,last_eol) in [("\r","\r","\r"),("\r","\n","\r\n"),("\n","\r\n","\r")]{
            let body=format!("# 前置\u{2028}# 注释{inner_eol}version: 2{last_eol}");
            let note=format!("前言{open_eol}```rich-table{open_eol}{body}```{last_eol}^tbl-1");
            let expected=format!("前言{open_eol}```rich-table{open_eol}---{open_eol}{body}---{last_eol}```{last_eol}^tbl-1");
            assert_eq!(normalize(&note).unwrap()["text"],expected);
            assert_eq!(normalize(&expected).unwrap()["changes"],json!([]));
            assert!(!crate::validate::validate_note(&expected).iter().any(|f|matches!(f.code,"TABLE_YAML_WRAPPER"|"TABLE_YAML"|"FENCE_UNCLOSED")));
        }
        let pseudo="```rich-table\nversion: 2\n# comment\u{2028}```";
        assert_eq!(normalize(pseudo).unwrap()["text"],pseudo);
        assert!(crate::validate::validate_note(pseudo).iter().any(|f|f.code=="FENCE_UNCLOSED"));
        let body="version: 2\ntitle: \"文字\u{2028}```\n  end\"\n";
        let note=format!("```rich-table\n{body}```\n^tbl-1");
        let expected=format!("```rich-table\n---\n{body}---\n```\n^tbl-1");
        assert_eq!(normalize(&note).unwrap()["text"],expected);
    }

    #[test]
    fn nested_markdown_labels_use_the_real_destination(){
        for note in ["[[2]](<#2 标题>)",r#"[[1]](foo.md "5 m")"#,"图~[[#foo]](other.md)"]{
            assert_eq!(normalize(note).unwrap()["text"],note);
            assert!(!crate::validate::validate_note(note).iter().any(|f|f.code=="OBJECT_LINK_TILDE"));
        }
        for note in ["图~[[2]](<#2 标题>)","图~[[#bad|[x]]](#other)"]{
            assert_eq!(normalize(note).unwrap()["text"],note.replacen('~',"",1));
            assert!(crate::validate::validate_note(note).iter().any(|f|f.code=="OBJECT_LINK_TILDE"));
        }
    }

    #[test]
    fn adjacent_wiki_links_and_diagnostic_lines_follow_markdown(){
        let note="概述\u{2028}图~[[#^fig-1|1]][^1]\n\n图~[[#first]][[#next]]、例~[1](<# ^ >)、图~[[# ^ |空]]";
        let expected="概述\u{2028}图[[#^fig-1|1]][^1]\n\n图[[#first]][[#next]]、例~[1](<# ^ >)、图~[[# ^ |空]]";
        assert_eq!(normalize(note).unwrap()["text"],expected);
        let lines:Vec<_>=crate::validate::validate_note(note).into_iter().filter(|f|f.code=="OBJECT_LINK_TILDE").map(|f|f.line).collect();
        assert_eq!(lines,vec![1,3]);
        assert!(object_tilde_lines(expected).unwrap().is_empty());
    }

    #[test]
    fn pipeline_write_normalized_to_and_vault_guard(){
        use crate::pipeline::{process_with_options,ProcessOptions};
        let dir=tempdir().unwrap();
        let src=dir.path().join("source.txt");fs::write(&src,b"src").unwrap();
        let cand=dir.path().join("note.md");
        fs::write(&cand,"---\r\ntype: note\r\n---\r\n\r\n# Title\r\n\r\n### 1.2 Foo 条目\r\n每60 min观测。\r\n\r\n**表1：** 测试表\r\n| 列A | 列B |\r\n| --- | --- |\r\n| 值1 | 值2 |\r\n^tbl-1\r\n").unwrap();
        let out_root=dir.path().join("out");
        let direct=dir.path().join("direct.md");
        let contract=json!({"schema_version":1,"sources":{"main":{"path":src,"sha256":files::digest(b"src")}},
            "counts":{"figures":0,"equations":0,"tables":1,"bibliography":0}});
        let r=process_with_options(Some(&cand),&Value::Null,&Value::Null,&out_root,&contract,Some(dir.path()),
            ProcessOptions{write_normalized_to:Some(&direct),strip_display_trailing_punctuation:true,force_lf:true,convert_markdown_tables:true,..ProcessOptions::default()},|_,_,_|{}).unwrap();
        assert_eq!(r["status"],"mechanical_pass","{r}");
        assert_eq!(r["published_candidate"]["written"],true);
        assert_eq!(r["summary"]["tables_converted"],1);
        let norm_json:Value=serde_json::from_str(&fs::read_to_string(r["outputs"]["normalization.json"]["path"].as_str().unwrap()).unwrap()).unwrap();
        assert!(norm_json.get("text").is_none(),"normalization.json should omit full text");
        let direct_text=fs::read_to_string(&direct).unwrap();
        assert!(!direct_text.contains('\r'),"force_lf should emit LF only");
        assert!(direct_text.contains("## 1 Foo条目"));
        assert!(direct_text.contains("```rich-table"),"{direct_text}");

        let vault=dir.path().join("vault");
        fs::create_dir_all(vault.join(".obsidian")).unwrap();
        let blocked_target=vault.join("03_Literature/note.md");
        assert!(process_with_options(Some(&cand),&Value::Null,&Value::Null,&out_root,&contract,Some(dir.path()),
            ProcessOptions{write_normalized_to:Some(&blocked_target),..ProcessOptions::default()},|_,_,_|{}).is_err());
    }
}
