//! Temporarily separate viewport chrome from the document raster. All mutations belong
//! to one isolated-world token; a new document or capture cannot release another mask.
use crate::{cdp::Cdp, error::{Result, other}, page, store::Pin};
use serde_json::{Value, json};

const PREPARE: &str = r#"(key => {
 const roots = [], pins = [], marked = [], animations = [];
 const release = () => {
   for (const a of animations) a.cancel();
   for (const el of marked) el.removeAttribute(key);
   clearTimeout(timer); removeEventListener('pagehide',release); removeEventListener('focus',release,true);
   document.removeEventListener('visibilitychange',visibility);
   delete globalThis[key];
 };
 const visibility = () => { if (!document.hidden) release(); };
 const timer = setTimeout(release,20000);
 globalThis[key] = {release, mask: () => {
   const failed=[];
   for (const [index,el] of roots.entries()) {
     const start=animations.length;
     try {
     // Visibility is inherited unless a child explicitly overrides it. Mask those
     // children as well. Finite effects expire even if the controller disconnects.
     for (const node of [el,...el.querySelectorAll('*')]) {
       if (getComputedStyle(node).visibility !== 'visible') continue;
       const a=node.animate([{visibility:'hidden'},{visibility:'hidden'}],20000);
       animations.push(a); a.currentTime=0;
       if (getComputedStyle(node).visibility !== 'hidden') throw Error('unmaskable');
     }
     } catch {
       for(const a of animations.splice(start)) a.cancel();
       failed.push(index);
     }
   }
   return failed;
 }};
 addEventListener('pagehide',release,{once:true}); addEventListener('focus',release,true);
 document.addEventListener('visibilitychange',visibility);
 try {
   const activeChildren = new Set();
   for (const el of document.querySelectorAll('body *')) {
     const s=getComputedStyle(el), inFixedShell=activeChildren.has(el);
     if ((!inFixedShell && !['fixed','sticky'].includes(s.position)) || s.visibility!=='visible' || +s.opacity===0 || roots.some(p=>p.contains(el))) continue;
     const r=el.getBoundingClientRect();
     let local=false;
     for(let p=el.parentElement;p && p!==document.documentElement;p=p.parentElement){
       const c=getComputedStyle(p);
       if(s.position==='sticky' ? p!==document.body && /(auto|scroll|hidden|overlay)/.test(c.overflowY) : [c.transform,c.filter,c.perspective,c.translate,c.scale,c.rotate].some(v=>v && v!=='none') || /layout|paint|strict|content/.test(c.contain) || /transform|filter|perspective/.test(c.willChange)){local=true;break;}
     }
     if(local && !inFixedShell) continue;
     if((s.position==='fixed' || inFixedShell) && s.pointerEvents==='none') {
       for(const child of el.children) activeChildren.add(child);
       continue;
     }
     if (r.width<=0 || r.height<=0 || r.bottom<=0 || r.right<=0 || r.top>=innerHeight || r.left>=innerWidth) continue;
     const visibleArea=(Math.min(innerWidth,r.right)-Math.max(0,r.left))*(Math.min(innerHeight,r.bottom)-Math.max(0,r.top));
     if(visibleArea>innerWidth*innerHeight/2) continue;
     let sticky=null;
     if(s.position==='sticky'){
       const top=parseFloat(s.top); if(!Number.isFinite(top) || Math.abs(r.top-top)>1) continue;
       const a=el.animate([{top:'auto',bottom:'auto'},{top:'auto',bottom:'auto'}],1000);
       let natural; try {a.currentTime=0;natural=el.getBoundingClientRect().top+scrollY;} finally {a.cancel();}
       if(natural>=r.top+scrollY-0.5) continue;
       // The element sticks within its containing block: a table cell's or row's is the table, not the row it sits in.
       let block=el.parentElement;
       while(block.parentElement && /^(contents|inline|table-row|table-row-group|table-header-group|table-footer-group)$/.test(getComputedStyle(block).display)) block=block.parentElement;
       sticky=[natural,top,block.getBoundingClientRect().bottom+scrollY];
     }
     if(pins.length>=128) throw Error('too many viewport elements');
     let x=Math.max(0,r.left), y=sticky ? r.top : Math.max(0,r.top), right=Math.min(innerWidth,r.right), bottom=Math.min(innerHeight,r.bottom);
     // Include overflowing menus, but not the off-screen contents of a scrolling pane.
     const clips=new Map();
     for(const child of el.querySelectorAll('*')) {
       const parent=child.parentElement, outer=clips.get(parent) || [0,0,innerWidth,innerHeight];
       const ps=getComputedStyle(parent), pr=parent.getBoundingClientRect();
       const clip=[ps.overflowX==='visible'?outer[0]:Math.max(outer[0],pr.left),ps.overflowY==='visible'?outer[1]:Math.max(outer[1],pr.top),
         ps.overflowX==='visible'?outer[2]:Math.min(outer[2],pr.right),ps.overflowY==='visible'?outer[3]:Math.min(outer[3],pr.bottom)];
       clips.set(child,clip);
       const cs=getComputedStyle(child); if(cs.visibility!=='visible' || +cs.opacity===0) continue;
       const b=child.getBoundingClientRect(), l=Math.max(b.left,clip[0]), t=Math.max(b.top,clip[1]), rr=Math.min(b.right,clip[2]), bb=Math.min(b.bottom,clip[3]);
       if(rr>l && bb>t) {x=Math.min(x,l);y=Math.min(y,t);right=Math.max(right,rr);bottom=Math.max(bottom,bb);}
     }
     const w=right-x,h=bottom-y;
     if(w*(bottom-Math.max(y,0))>innerWidth*innerHeight/2) continue;
     if(sticky) {const shift=y-r.top; sticky[0]+=shift;sticky[1]+=shift;}
     if (el.hasAttribute(key)) throw Error('pin marker collision');
     el.setAttribute(key,String(pins.length));marked.push(el);roots.push(el);
     let shape=s;
     // A transparent positioning wrapper can be square while its only painted child is a pill.
     if(el.childElementCount===1 && s.backgroundColor==='rgba(0, 0, 0, 0)' && s.backgroundImage==='none' && s.borderWidth==='0px' && s.boxShadow==='none'){
       const child=el.firstElementChild, b=child.getBoundingClientRect();
       if(['left','right','top','bottom'].every(k=>Math.abs(b[k]-r[k])<0.5) &&
          ['::before','::after'].every(p=>['normal','none'].includes(getComputedStyle(el,p).content))) shape=getComputedStyle(child);
     }
     pins.push({rect:[x+scrollX,y+scrollY,w,h],sticky,pass:s.pointerEvents==='none',radius:Math.min(parseFloat(shape.borderTopLeftRadius)||0,w/2,h/2)});
   }
   // Both crops come from a composite screenshot. Do not move a sticky crop that
   // contains pixels from a fixed layer to a second place as it unsticks.
   const fixed=pins.filter(p=>!p.sticky), baked=new Set();
   const overlaps=([x,y,w,h], [a,b,c,d])=>x<a+c && a<x+w && y<b+d && b<y+h;
   for(const s of pins.filter(p=>p.sticky)) for(const f of fixed) {
     if(overlaps(f.rect,s.rect)) { baked.add(s); baked.add(f); }
   }
   for(let i=pins.length-1;i>=0;i--) {
     if(baked.has(pins[i])) {
       roots[i].removeAttribute(key); roots.splice(i,1);pins.splice(i,1);
     }
   }
   roots.forEach((el,i)=>el.setAttribute(key,String(i)));
   if(!pins.length) release();
   return pins;
 } catch(e){ release();throw e; }
})"#;

/// Capture ownership before masking. Each pin has its own document-space image,
/// including any part of a sticky header above the saved viewport.
impl super::Inner {
    pub(super) async fn capture_planes(&self, id: &str, session: &str, m: &page::Metrics, panes: &[crate::store::Pane], page_h: u32,
        separate: bool, deep: bool, zoom: f64, scale: f64, files: &mut Vec<(String, Vec<u8>)>,
    ) -> Result<std::result::Result<(crate::layers::Extracted, Option<Mask>), super::Skip>> {
        let mut mask = None;
        let start = files.len();
        let attempt: Result<_> = async {
        let mut pins = if separate {
            let (guard, mut pins) = Mask::prepare(&self.cdp, session, id).await?;
            let guard = mask.insert(guard);
            if !pins.is_empty() && !panes.is_empty() {
                let selectors: Vec<_> = panes.iter().map(|p| &p.sel).collect();
                let owners = page::call_top(&self.cdp, session, id, "(k,sels)=>sels.map(s=>{try{return document.querySelector(s)?.closest('['+k+']')?.getAttribute(k)??null}catch{return null}})", &[json!(guard.marker),json!(selectors)]).await?;
                for (index, owner) in owners.as_array().into_iter().flatten().enumerate() {
                    if let Some(pin) = owner.as_str().and_then(|v| v.parse::<usize>().ok()).and_then(|i| pins.get_mut(i)) { pin.panes.push(index); }
                }
            }
            pins
        } else { Vec::new() };
        let snap = self.capture_ordered_snapshot(session, pins.len() > 1).await?;
        let mut failed = Vec::new();
        if !pins.is_empty() {
            if self.came_into_view(id, deep) { return Ok(Err(super::Skip::BecameActive)); }
            // 모든 조각을 한 번에 찍어 나눈다. 조각마다 따로 찍으면 크로미움은 찍을 때마다 보기를 그 조각 크기로 줄이고, 그 밖으로 밀린 다른 고정 요소 레이어의
            // 타일을 버린다. 다음 조각이 그 레이어를 찍을 때는 그 타일을 다시 그리기 전에 화면을 내보내 그 요소가 빠진 그림이 나왔다
            // (실측: 오른쪽 아래 "맨 위로" 단추가 빈 조각으로 저장됐다. 추적에서 그 레이어의 타일이 그림 없이 그려졌다).
            let rects: Vec<_> = pins.iter().map(|p| p.rect).collect();
            let union = union_of(&rects);
            let [ux,uy,uw,uh] = union;
            let pic = self.shot(id, session, json!({"format":"png","captureBeyondViewport":true,
                "clip":{"x":ux*zoom,"y":uy*zoom,"width":uw*zoom,"height":uh*zoom,"scale":scale}})).await?;
            let crops = tokio::task::spawn_blocking(move || crop_pins(&pic, union, rects.into_iter()))
                .await.map_err(|e| other(format!("pin crop: {e}")))??;
            for (i,pin) in pins.iter_mut().enumerate() { pin.crop = Some(i); }
            let at = page::metrics(&self.cdp,session,id).await?;
            if at.href != m.href || (at.x,at.y,at.vw,at.vh) != (m.x,m.y,m.vw,m.vh) { return Ok(Err(super::Skip::Scrolled)); }
            failed = mask.as_ref().unwrap().hide().await?;
            for (i,pic) in crops.into_iter().enumerate() {
                if !failed.contains(&i) { files.push((format!("pin{i}"),pic)); }
            }
        }
        Ok(Ok(crate::layers::extract_planes(&snap, f64::from(page_h), &m.href, m.dpr, crate::layers::Limits::SAVED,
            mask.as_ref().map_or("", |g| g.marker.as_str()), pins, &failed)))
        }.await;
        match attempt {
            Ok(Ok(ex)) => { if ex.layers.pins.is_empty() { files.truncate(start); } Ok(Ok((ex, mask))) }
            Ok(Err(skip)) => Ok(Err(skip)),
            // 붙박이 조각을 찍기 전에 페이지가 받는 resize를 붙잡지 못했다(`quiet`): 이번에는 얼리지 않는다
            Err(e) if super::quiet::lost(&e) => {
                files.truncate(start);
                if let Some(g) = mask.as_mut() { g.restore().await?; }
                Ok(Err(super::Skip::Working))
            }
            Err(_) if separate => {
                files.truncate(start);
                if let Some(g) = mask.as_mut() { g.restore().await?; }
                if self.came_into_view(id, deep) { return Ok(Err(super::Skip::BecameActive)); }
                let snap = self.capture_snapshot(session).await?;
                Ok(Ok((crate::layers::extract(&snap, f64::from(page_h), &m.href, m.dpr), None)))
            }
            Err(e) => Err(e),
        }
    }
}

/// 조각 영역(`[x,y,너비,높이]`, 문서 좌표)을 모두 감싸는 영역. 조각이 없으면 빈 영역이다.
fn union_of(rects: &[[f64; 4]]) -> [f64; 4] {
    rects.iter().map(|&[x, y, w, h]| [x, y, x + w, y + h])
        .reduce(|[l, t, r, b], [pl, pt, pr, pb]| [l.min(pl), t.min(pt), r.max(pr), b.max(pb)])
        .map(|[l, t, r, b]| [l, t, r - l, b - t]).unwrap_or_default()
}

/// 모든 조각을 담은 그림(`png`, 문서 좌표의 `union`을 찍은 것)에서 조각마다의 영역(`rects`, 문서 좌표)을 잘라 JPEG로 낸다(`pinN`으로 저장하는 형식).
fn crop_pins(png: &[u8], union: [f64; 4], rects: impl Iterator<Item = [f64; 4]>) -> Result<Vec<Vec<u8>>> {
    let img = image::load_from_memory_with_format(png, image::ImageFormat::Png).map_err(|e| other(format!("pin capture: {e}")))?.to_rgb8();
    let [ux, uy, uw, uh] = union;
    let (iw, ih) = img.dimensions();
    // 문서 좌표 → 그림의 화소(찍은 배율과 반올림은 그림 크기가 말해 준다)
    let px = |v: f64, from: f64, span: f64, size: u32| (((v - from) / span * f64::from(size)).round().max(0.0) as u32).min(size);
    rects.map(|[x, y, w, h]| {
        let (l, t) = (px(x, ux, uw, iw), px(y, uy, uh, ih));
        let (r, b) = (px(x + w, ux, uw, iw).max(l + 1).min(iw), px(y + h, uy, uh, ih).max(t + 1).min(ih));
        let mut out = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 90)
            .encode_image(&image::imageops::crop_imm(&img, l, t, r - l, b - t).to_image())
            .map_err(|e| other(format!("pin crop: {e}")))?;
        Ok(out)
    }).collect()
}

pub(super) struct Mask { cdp: Cdp, session: String, id: String, pub marker: String, armed: bool }
impl Mask {
    pub async fn prepare(cdp: &Cdp, session: &str, id: &str) -> Result<(Self,Vec<Pin>)> {
        let mut m=Self {cdp:cdp.clone(),session:session.into(),id:id.into(),marker:format!("data-tr-pin-{}",crate::util::new_id()),armed:true};
        let v=page::call_top(cdp,session,id,PREPARE,&[json!(m.marker)]).await?;
        let pins:Vec<Pin>=serde_json::from_value(v)?;
        m.armed=!pins.is_empty();
        Ok((m,pins))
    }
    pub async fn hide(&self) -> Result<Vec<usize>> {
        let failed=page::call_top(&self.cdp,&self.session,&self.id,"k=>globalThis[k]?.mask()",&[json!(self.marker)]).await?;
        Ok(serde_json::from_value(failed)?)
    }
    pub async fn restore(&mut self) -> Result<()> {
        if self.armed {
            let ok=page::call_top(&self.cdp,&self.session,&self.id,"k=>{const m=globalThis[k];if(!m)return false;m.release();return true}",&[json!(self.marker)]).await?;
            self.armed=false;
            if ok!=Value::Bool(true){return Err(other("viewport capture expired or became visible"));}
        } Ok(())
    }
}
impl Drop for Mask {
    fn drop(&mut self){if self.armed { let (c,s,i,k)=(self.cdp.clone(),self.session.clone(),self.id.clone(),self.marker.clone());tokio::spawn(async move {let _=page::call_top(&c,&s,&i,"k=>globalThis[k]?.release()",&[json!(k)]).await;}); }}
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 감싸는 영역은 조각 하나가 원점 밖에 있어도, 첫 조각이 오른쪽·아래로 가장 멀리 뻗어도 맞고, 잘라 낸 조각은 저마다 제 화소 크기다.
    #[test]
    fn pins_are_cut_from_one_shot_of_their_union() {
        assert_eq!(union_of(&[[20.0, 20.0, 40.0, 40.0]]), [20.0, 20.0, 40.0, 40.0]);
        let rects = [[100.0, 200.0, 50.0, 60.0], [10.0, 20.0, 30.0, 30.0]];
        let union = union_of(&rects);
        assert_eq!(union, [10.0, 20.0, 140.0, 240.0]);
        // 배율 2로 찍은 그림
        let mut png = Vec::new();
        image::RgbImage::new(280, 480).write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
        let sizes: Vec<_> = crop_pins(&png, union, rects.into_iter()).unwrap().iter()
            .map(|j| image::load_from_memory_with_format(j, image::ImageFormat::Jpeg).unwrap().to_rgb8().dimensions()).collect();
        assert_eq!(sizes, [(100, 120), (60, 60)]);
    }
}
