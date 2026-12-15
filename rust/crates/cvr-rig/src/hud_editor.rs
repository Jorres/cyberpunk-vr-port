//! Patch 44. XInput publishes samples only. The HUD's game-thread callback owns editing and I/O.
use std::{path::PathBuf, sync::Mutex, time::{Instant,Duration}};
type Layout = [f32; 24];
// x, y, scale, optional width per group, plus independent helmet height.
const DEFAULT:Layout=[0.,0.,1.,2800., 0.,0.,1.8,0., 0.,0.,1.,1800., 0.,0.,1.,0., 0.,0.,1.,1800., 0.,0.,1.6,1800.];
const KEYS:[&str;6]=["frame","vitals","client","choice","scene","joyware"];
#[derive(Clone,Copy)]
struct Profile {v:Layout,height:f32}
const BASE:Profile=Profile{v:DEFAULT,height:1650.};
fn path()->Option<PathBuf>{Some(std::env::current_exe().ok()?.parent()?.parent()?.parent()?.join("cyberpunkvrport/vr-hud-layout.ini"))}
struct Editor {
 saved:[Profile;3], work:[Profile;3], slot:usize, original:usize, item:usize,
 active:bool, ready:bool, failed:bool, last:Instant, prev:u16,
}
static STATE:Mutex<Option<Editor>>=Mutex::new(None);
#[derive(Default,Copy,Clone)]
struct Input {buttons:u16, axes:[f32;4], fine:bool,height:bool, sampled:Option<Instant>,until:Option<Instant>}
static INPUT:Mutex<Input>=Mutex::new(Input{buttons:0,axes:[0.;4],fine:false,height:false,sampled:None,until:None});
pub fn capture(buttons:u16,axes:[f32;4],fine:bool,height:bool)->bool{
 let Ok(mut i)=INPUT.lock() else{return false};
 if !i.until.is_some_and(|t|t>Instant::now()){return false}
 *i=Input{buttons,axes,fine,height,sampled:Some(Instant::now()),until:i.until};
 true
}
fn limit(j:usize,x:f32)->f32{
 match j%4 {2=>x.clamp(0.25,3.),3=>if DEFAULT[j]==0.{0.}else{x.clamp(400.,4200.)},_=>x.clamp(-2000.,2000.)}
}
impl Editor{
 fn load()->Self{
 let mut e=Self{saved:[BASE;3],work:[BASE;3],slot:0,original:0,item:0,active:false,ready:false,failed:false,last:Instant::now(),prev:0};
 if let Some(s)=path().and_then(|p|std::fs::read_to_string(p).ok()){
 for line in s.lines(){
 let Some((k,v))=line.split_once('=') else{continue};
 if k=="active"{e.slot=v.parse::<usize>().unwrap_or(0).min(2);continue}
 for (n,p) in e.saved.iter_mut().enumerate(){
 if k==format!("{}.height",n+1){if let Ok(h)=v.parse::<f32>(){if h.is_finite(){p.height=h.clamp(300.,3600.)}}}
 for (g,key) in KEYS.iter().enumerate(){if k==format!("{}.{key}",n+1){
 for (a,x) in v.split_whitespace().take(4).enumerate(){if let Ok(f)=x.parse::<f32>(){if f.is_finite(){p.v[g*4+a]=limit(g*4+a,f)}}}
 }}
 }}
 }
 e.work=e.saved;e.original=e.slot;e
 }
 fn save(&self)->Option<()>{
 let path=path()?;let tmp=path.with_extension("tmp");
 let mut s=format!("active={}\n",self.slot);
 for (n,p) in self.work.iter().enumerate(){
 s+=&format!("{}.height={}\n",n+1,p.height);
 for (g,key) in KEYS.iter().enumerate(){let v=&p.v[g*4..];s+=&format!("{}.{key}={} {} {} {}\n",n+1,v[0],v[1],v[2],v[3]);}
 }
 std::fs::write(&tmp,s).ok()?;std::fs::rename(tmp,path).ok()
 }
 fn cancel(&mut self){self.active=false;self.slot=self.original;self.work=self.saved;}
 fn tick(&mut self){
 if !self.active{return}
 let now=Instant::now();let dt=now.duration_since(self.last).as_secs_f32();self.last=now;
 if dt>1.5{self.cancel();return}
 let Ok(mut input)=INPUT.lock() else{self.cancel();return};
 input.until=Some(now+Duration::from_millis(650));
 let i=*input;drop(input);
 if !i.sampled.is_some_and(|t|t.elapsed().as_millis()<180){return}
 let b=i.buttons & 0xf0c0;
 let down=b & !self.prev; self.prev=b;
 if !self.ready{self.ready=b==0 && i.axes.iter().all(|v|v.abs()<0.3);return}
 if down&0x2000!=0 {self.cancel();return}
 if down&0x1000!=0 {
 if self.save().is_some(){self.saved=self.work;self.original=self.slot;self.active=false;}else{self.failed=true;}
 return
 }
 if down&0x4000!=0{self.item=(self.item+1)%6}
 if down&0x8000!=0{self.item=(self.item+5)%6}
 if down&0x40!=0{self.slot=(self.slot+1)%3}
 let p=&mut self.work[self.slot];let j=self.item*4;
 if down&0x80!=0{p.v[j..j+4].copy_from_slice(&DEFAULT[j..j+4]);if j==0{p.height=BASE.height}return}
 let speed=dt.min(0.065)*if i.fine{0.16}else{1.};
 let [x,y,w,z]=i.axes.map(|v|v.signum()*((v.abs()-0.22)/0.78).clamp(0.,1.).powi(2)*speed);
 p.v[j]=limit(j,p.v[j]+x*920.); p.v[j+1]=limit(j+1,p.v[j+1]-y*920.);
 p.v[j+3]=limit(j+3,p.v[j+3]+w*1050.);
 if j==0 && i.height{p.height=(p.height+z*1050.).clamp(300.,3600.)}else{p.v[j+2]=limit(j+2,p.v[j+2]+z*0.85);}
 }
}
pub fn start(){
 if let Ok(mut state)=STATE.lock(){
 let e=state.get_or_insert_with(Editor::load);e.cancel();e.active=true;e.ready=false;e.failed=false;e.last=Instant::now();
 if let Ok(mut i)=INPUT.lock(){*i=Input::default();}
 }}
pub fn stop(){if let Ok(mut state)=STATE.lock(){if let Some(e)=state.as_mut(){e.cancel()}}}
pub fn read(key:i32)->f32{
 let Ok(mut state)=STATE.lock() else{return 0.};
 let e=state.get_or_insert_with(Editor::load);
 match key{
 -1=>{e.tick();if e.active{(e.item+1) as f32}else{0.}},
 -2=>(e.slot+1) as f32,-3=>if e.failed{1.}else{0.},-4=>if e.ready{1.}else{0.},
 24=>e.work[e.slot].height,0..=23=>e.work[e.slot].v[key as usize],_=>0.
 }
}
