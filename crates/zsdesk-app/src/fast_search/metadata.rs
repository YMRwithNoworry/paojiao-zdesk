//! Compact filename columns; only result rows materialize full paths.
use std::{borrow::Cow,collections::HashMap,hash::{Hash,Hasher},ffi::{OsStr,OsString},os::windows::ffi::{OsStrExt,OsStringExt},path::{Path,PathBuf}};
use anyhow::{Result,ensure,Context};
pub const NONE:u32=u32::MAX;
pub const DIRECTORY:u8=1;
pub const REPARSE:u8=2;
pub const DEAD:u8=4;
pub const EXCLUDED:u8=8;
pub const MARK:u8=16;
pub const BLOCKED:u8=32;
pub const UNKNOWN:u64=u64::MAX;
pub const MAX_ROWS:usize=32_000_000;
pub const MAX_HEAP_BYTES:usize=512*1024*1024;
// Compacted and restored columns have no spare capacity. Vec's default growth
// doubles every column on the first journal append, even for one changed file.
fn reserve_column<T>(column:&mut Vec<T>,additional:usize)->Result<()>{
    let required=column.len().checked_add(additional).ok_or_else(||anyhow::anyhow!("索引列超出容量"))?;
    if required>column.capacity(){
        let element=std::mem::size_of::<T>().max(1);
        let growth=(column.capacity()/8).clamp((4096/element).max(1),(1024*1024/element).max(1));
        let capacity=required.max(column.capacity().saturating_add(growth));
        column.try_reserve_exact(capacity-column.len())?;
    }
    Ok(())
}
pub struct VolumeIndex {
    pub root:PathBuf,pub serial:u32,pub journal_id:u64,pub checkpoint:i64,pub has_journal:bool,
    pub mft:bool,pub denied:u64,pub index:Index,
    /// Most recent maintenance pass only. Historical totals in snapshots have no path or error code.
    pub read_issue:Option<(u64,String)>,
    /// Directory identities still needing enumeration; identities survive compaction.
    pub pending_dirs:Vec<u64>,
}

impl VolumeIndex {
    pub fn note_read_error(&mut self, id:u64, error:&anyhow::Error) {
        self.denied = self.denied.saturating_add(1);
        let count = self.read_issue.as_ref().map_or(1, |(n,_)|n.saturating_add(1));
        let location=self.index.rows_for_id(id).into_iter().find_map(|row|self.index.path(&self.root,row))
            .map_or_else(||format!("ID {id}"),|path|path.display().to_string());
        self.read_issue=Some((count,format!("{location} ({error:#})")));
    }
}

#[derive(Default)]
pub struct Names {
    // Names that already equal the search spelling reuse its bytes. ASCII names
    // that differ only in case keep one bit per byte instead of a second copy;
    // their end offset carries CASE_MASK.
    originals: Vec<u8>,
    original_ends: Vec<u32>,
    pub folded: String,
    pub folded_starts: Vec<u32>,
    // Snapshot queries use only the packed columns. Allocate the mutation table on the first journal edit.
    slots: Vec<u32>,
}
const CASE_MASK:u32=1<<31;
impl Names {
    pub fn new() -> Self { Self { folded_starts:vec![0], ..Default::default() } }
    pub fn len(&self) -> usize { self.original_ends.len() }
    pub fn folded(&self,id:u32) -> &str {
        let id=id as usize;
        &self.folded[self.folded_starts[id] as usize..self.folded_starts[id+1] as usize]
    }
    fn original(&self,id:u32) -> (&[u8],bool) {
        let i=id as usize;
        let start=i.checked_sub(1).map_or(0,|prev|self.original_ends[prev]&!CASE_MASK) as usize;
        let end=self.original_ends[i];
        (&self.originals[start..(end&!CASE_MASK) as usize],end&CASE_MASK!=0)
    }
    pub fn get(&self,id:u32) -> Cow<'_,OsStr> {
        let (raw,mask)=self.original(id);
        if mask {
            let mut bytes=self.folded(id).as_bytes().to_vec();
            for (at,byte) in bytes.iter_mut().enumerate(){if raw[at/8]&(1<<(at%8))!=0{*byte=byte.to_ascii_uppercase();}}
            // ASCII bytes stay valid in every encoding OsStr accepts.
            return Cow::Owned(unsafe { OsString::from_encoded_bytes_unchecked(bytes) });
        }
        if raw.is_empty() { return Cow::Borrowed(OsStr::new(self.folded(id))); }
        // Every complete slice was copied from one OsStr::as_encoded_bytes in
        // this process. On-disk UTF-16 is converted through OsString::from_wide.
        Cow::Borrowed(unsafe { OsStr::from_encoded_bytes_unchecked(raw) })
    }
    /// Compares a stored name with `name` without materializing case-masked spellings.
    pub fn equals(&self,id:u32,name:&OsStr) -> bool {
        let (raw,mask)=self.original(id);
        let bytes=name.as_encoded_bytes();
        if !mask {return if raw.is_empty(){bytes==self.folded(id).as_bytes()}else{bytes==raw};}
        let folded=self.folded(id).as_bytes();
        bytes.len()==folded.len()&&bytes.iter().zip(folded).enumerate().all(|(at,(b,f))|
            *b==if raw[at/8]&(1<<(at%8))!=0{f.to_ascii_uppercase()}else{*f})
    }
    fn hash(name:&OsStr)->u64 {
        let mut hash=std::collections::hash_map::DefaultHasher::new();name.hash(&mut hash);hash.finish()
    }
    fn reserve_slots(&mut self) -> Result<()> {
        let needed=self.len().checked_add(1).context("文件名索引超出容量")?;
        if needed <= self.slots.len()/4*3 {return Ok(());}
        let size=(needed+needed.div_ceil(3)).next_power_of_two().max(16);
        let mut slots=Vec::new();
        slots.try_reserve_exact(size)?;
        slots.resize(size,NONE);
        for id in 0..self.len() as u32 {
            let mut at=Self::hash(&self.get(id)) as usize & (size-1);
            while slots[at]!=NONE {at=(at+1)&(size-1);}
            slots[at]=id;
        }
        self.slots=slots;
        Ok(())
    }
    fn push_original(&mut self,name:&OsStr,folded:&str)->Result<()> {
        let bytes=name.as_encoded_bytes();
        let mut flag=0;
        if bytes!=folded.as_bytes() {
            let mask=bytes.is_ascii()&&bytes.len()==folded.len()&&bytes.eq_ignore_ascii_case(folded.as_bytes());
            let length=if mask{bytes.len().div_ceil(8)}else{bytes.len()};
            ensure!(self.originals.len()+length<CASE_MASK as usize,"文件名索引超出容量");
            reserve_column(&mut self.originals,length)?;
            if mask {
                let start=self.originals.len();self.originals.resize(start+length,0);
                for (at,byte) in bytes.iter().enumerate(){if byte.is_ascii_uppercase(){self.originals[start+at/8]|=1<<(at%8);}}
                flag=CASE_MASK;
            } else {self.originals.extend_from_slice(bytes);}
        }
        self.original_ends.push(self.originals.len() as u32|flag);
        Ok(())
    }
    pub fn intern(&mut self,name:&OsStr)->Result<u32>{
        self.reserve_slots()?;
        let mask=self.slots.len()-1;
        let mut at=Self::hash(name) as usize & mask;
        while self.slots[at]!=NONE {
            let id=self.slots[at];
            if self.equals(id,name) {return Ok(id);}
            at=(at+1)&mask;
        }
        let count=name.encode_wide().count();
        ensure!(count<=255&&!name.as_encoded_bytes().iter().any(|b|matches!(*b,0|47|92))&&name!="."&&name!="..","索引名称无效");
        let folded=name.to_string_lossy().to_lowercase();
        ensure!(self.len()<MAX_ROWS && self.folded.len()+folded.len()<u32::MAX as usize,"文件名索引超出容量");
        reserve_column(&mut self.original_ends,1)?;reserve_column(&mut self.folded_starts,1)?;
        if self.folded.capacity()-self.folded.len()<folded.len(){
            let growth=(self.folded.capacity()/8).clamp(4096,1024*1024);
            self.folded.try_reserve_exact(folded.len().max(growth))?;
        }
        let id=self.len() as u32;self.push_original(name,&folded)?;
        self.folded.push_str(&folded);self.folded_starts.push(self.folded.len() as u32);
        self.slots[at]=id;Ok(id)
    }
    pub fn restore(units:Vec<u16>,starts:Vec<u32>,folded:Vec<u8>,folded_starts:Vec<u32>,cancel:&impl Fn()->bool)->Result<Self>{
        ensure!(starts.first()==Some(&0)&&folded_starts.first()==Some(&0)&&starts.len()==folded_starts.len()
            &&starts.last().copied()==Some(units.len() as u32)&&folded_starts.last().copied()==Some(folded.len() as u32),"快照名称列长度不一致");
        let folded=String::from_utf8(folded)?;
        let mut names=Self::default();
        names.original_ends.try_reserve_exact(starts.len()-1)?;
        for (i,pair) in starts.windows(2).enumerate(){
            if i%4096==0 {ensure!(!cancel(),"快照读取已取消");}
            let wide=units.get(pair[0] as usize..pair[1] as usize).context("快照名称偏移无效")?;
            ensure!(wide.len()<=255&&!wide.iter().any(|u|matches!(*u,0|47|92))&&wide!=[46]&&wide!=[46,46],"快照名称无效");
            let lower=folded.get(folded_starts[i] as usize..folded_starts[i+1] as usize).context("快照名称偏移无效")?;
            if lower.len()==wide.len() && lower.is_ascii() && lower.bytes().zip(wide).all(|(b,&u)|u==u16::from(b) && !b.is_ascii_uppercase()) {
                names.original_ends.push(names.originals.len() as u32);
            } else {
                let name=OsString::from_wide(wide);
                ensure!(name.to_string_lossy().to_lowercase()==lower,"快照名称规范化不一致");
                names.push_original(&name,lower)?;
            }
        }
        names.folded=folded;names.folded_starts=folded_starts;Ok(names)
    }
    pub fn restore_compact(folded:Vec<u8>,starts:Vec<u32>,mut spelling:impl FnMut()->Result<Option<OsString>>,cancel:&impl Fn()->bool)->Result<Self>{
        ensure!(starts.first()==Some(&0)&&starts.last().copied()==Some(folded.len() as u32),"快照名称列长度不一致");
        let folded=String::from_utf8(folded)?;
        let mut names=Self::default();
        names.original_ends.try_reserve_exact(starts.len()-1)?;
        for (id,pair) in starts.windows(2).enumerate() {
            if id%4096==0 {ensure!(!cancel(),"快照读取已取消");}
            let lower=folded.get(pair[0] as usize..pair[1] as usize).context("快照名称偏移无效")?;
            ensure!(!lower.bytes().any(|b|matches!(b,0|47|92))&&lower!="."&&lower!="..","快照名称无效");
            if let Some(name)=spelling()? {
                ensure!(name.to_string_lossy().to_lowercase()==lower,"快照名称规范化不一致");
                names.push_original(&name,lower)?;
            } else {
                let valid=if lower.is_ascii(){lower.len()<=255&&!lower.bytes().any(|b|b.is_ascii_uppercase())}
                    else{lower.encode_utf16().count()<=255 && lower.to_lowercase()==lower};
                ensure!(valid,"快照名称规范化不一致");
                names.original_ends.push(names.originals.len() as u32);
            }
        }
        names.folded=folded;
        names.folded_starts=starts;
        Ok(names)
    }
    pub fn bytes(&self)->usize{self.originals.capacity()+self.original_ends.capacity()*4+self.folded.capacity()+self.folded_starts.capacity()*4+self.slots.capacity()*4}
    pub fn shrink(&mut self){self.originals.shrink_to_fit();self.original_ends.shrink_to_fit();self.folded.shrink_to_fit();self.folded_starts.shrink_to_fit();self.slots.shrink_to_fit();}
}
pub struct Attributes {pub size:Vec<u64>,pub modified:Vec<u64>}
/// One child-list head per directory. Each 64-row block records which rows
/// are directories and the offset of its first entry in heads.
#[derive(Default)]
struct DirectoryHeads {
    bitmap: Vec<u64>,
    base: Vec<u32>,
    heads: Vec<u32>,
}
impl DirectoryHeads {
    fn reserve(&mut self,row:usize,directory:bool)->Result<()> {
        if row%64==0 {reserve_column(&mut self.bitmap,1)?;reserve_column(&mut self.base,1)?;}
        if directory{reserve_column(&mut self.heads,1)?;}
        Ok(())
    }
    fn push(&mut self,row:usize,directory:bool){
        if row%64==0{self.base.push(self.heads.len() as u32);self.bitmap.push(0);}
        if directory{self.bitmap[row/64]|=1u64<<(row%64);self.heads.push(NONE);}
    }
    fn slot(&self,row:u32)->Option<usize>{
        let block=row as usize/64;let mask=1u64<<(row%64);
        let bits=*self.bitmap.get(block)?;
        (bits&mask!=0).then(||(self.base[block]+(bits&(mask-1)).count_ones()) as usize)
    }
    fn get(&self,row:u32)->u32{self.slot(row).map_or(NONE,|at|self.heads[at])}
    fn replace(&mut self,row:u32,head:u32)->u32{
        self.slot(row).map_or(NONE,|at|std::mem::replace(&mut self.heads[at],head))
    }
    fn rebuild(&mut self,flags:&[u8]){
        self.bitmap.clear();self.base.clear();self.heads.clear();
        let blocks=flags.len().div_ceil(64);
        self.bitmap.reserve_exact(blocks);self.base.reserve_exact(blocks);
        self.heads.reserve_exact(flags.iter().filter(|f|**f&DIRECTORY!=0).count());
        for (row,flag) in flags.iter().enumerate(){self.push(row,flag&DIRECTORY!=0);}
        self.bitmap.shrink_to_fit();self.base.shrink_to_fit();self.heads.shrink_to_fit();
    }
    fn bytes(&self)->usize{self.bitmap.capacity()*8+(self.base.capacity()+self.heads.capacity())*4}
}
pub struct Index {
    pub ids:Vec<u64>,pub parent:Vec<u32>,pub name:Vec<u32>,pub flags:Vec<u8>,pub names:Names,
    pub attributes:Option<Attributes>,order:Vec<u32>,delta:HashMap<u64,Vec<u32>>,building:bool,first:DirectoryHeads,next:Vec<u32>,
}
impl Index {
    pub fn new(root_id:u64,metadata:bool)->Self{
        let mut value=Self{ids:Vec::new(),parent:Vec::new(),name:Vec::new(),flags:Vec::new(),names:Names::new(),
            attributes:metadata.then(||Attributes{size:Vec::new(),modified:Vec::new()}),order:Vec::new(),delta:HashMap::new(),building:true,first:DirectoryHeads::default(),next:Vec::new()};
        value.append(root_id,NONE,OsStr::new(""),DIRECTORY).unwrap();value.reindex();value
    }
    pub fn len(&self)->usize{self.ids.len()}
    pub fn live(&self,row:u32)->bool{self.flags.get(row as usize).is_some_and(|f|f&DEAD==0)}
    pub fn searchable(&self,row:u32)->bool {
        self.searchable_with_parent(row,&mut None)
    }
    /// Sibling rows often follow one another. Their ancestor visibility is identical
    /// for this scan, including the 1024-level limit and excluded directory rule.
    pub fn searchable_with_parent(&self,row:u32,last:&mut Option<(u32,bool)>)->bool {
        let Some(&flags)=self.flags.get(row as usize) else {return false;};
        if row==0 || flags&(DEAD|BLOCKED)!=0 {return false;}
        let parent=self.parent[row as usize];
        if let Some((id,visible))=*last {if id==parent{return visible;}}
        let mut at=parent;
        let mut visible=false;
        for _ in 1..1024 {
            let Some(&flags)=self.flags.get(at as usize) else {break;};
            if flags&(DEAD|BLOCKED|EXCLUDED)!=0 {break;}
            if at==0 {visible=true;break;}
            at=self.parent[at as usize];
        }
        *last=Some((parent,visible));visible
    }
    pub fn is_dir(&self,row:u32)->bool{self.flags[row as usize]&DIRECTORY!=0}
    pub fn rows_for_id(&self,id:u64)->Vec<u32>{
        let start=self.order.partition_point(|row|self.ids[*row as usize]<id);
        let mut rows=self.order[start..].iter().take_while(|row|self.ids[**row as usize]==id).copied().filter(|row|self.live(*row)).collect::<Vec<_>>();
        rows.extend(self.delta.get(&id).into_iter().flatten().copied().filter(|row|self.live(*row)));rows
    }
    pub fn directory_for_id(&self,id:u64)->Option<u32>{
        let start=self.order.partition_point(|row|self.ids[*row as usize]<id);
        self.order[start..].iter().take_while(|row|self.ids[**row as usize]==id).chain(self.delta.get(&id).into_iter().flatten())
            .copied().find(|row|self.live(*row)&&self.is_dir(*row))
    }
    /// True when `id` already names `parent` or one of its ancestors. A bind or virtualized
    /// view can list a directory again below itself; that entry is an alias, never a child.
    pub fn aliases_ancestor(&self,parent:u32,id:u64)->bool{
        let mut at=parent;for _ in 0..1024{let Some(&value)=self.ids.get(at as usize)else{return false;};if value==id{return true;}if at==0{return false;}at=self.parent[at as usize];}false
    }
    pub fn begin_build(&mut self){self.building=true;}
    pub fn children(&self,parent:u32)->Vec<u32>{
        let mut rows=Vec::new();let mut row=self.first.get(parent);
        while row!=NONE&&rows.len()<=self.len(){if self.live(row){rows.push(row);}row=self.next[row as usize];}rows
    }
    pub fn append(&mut self,id:u64,parent:u32,name:&OsStr,flags:u8)->Result<u32>{
        ensure!(self.len()<MAX_ROWS,"索引项目数量超过上限");
        if self.len()%4096==0{ensure!(self.heap_bytes()<MAX_HEAP_BYTES,"自带索引超过内存预算，请启用开发目录排除或关闭属性索引");}
        reserve_column(&mut self.ids,1)?;reserve_column(&mut self.parent,1)?;reserve_column(&mut self.name,1)?;reserve_column(&mut self.flags,1)?;self.first.reserve(self.len(),flags&DIRECTORY!=0)?;reserve_column(&mut self.next,1)?;
        if let Some(attrs)=&mut self.attributes{reserve_column(&mut attrs.size,1)?;reserve_column(&mut attrs.modified,1)?;}
        if !self.building{self.delta.try_reserve(1)?;self.delta.entry(id).or_default().try_reserve(1)?;}
        let name=self.names.intern(name)?;let row=self.len()as u32;
        self.ids.push(id);self.parent.push(parent);self.name.push(name);self.flags.push(flags);self.first.push(row as usize,flags&DIRECTORY!=0);self.next.push(NONE);
        if let Some(attrs)=&mut self.attributes{attrs.size.push(UNKNOWN);attrs.modified.push(UNKNOWN);}
        self.next[row as usize]=self.first.replace(parent,row);
        if !self.building{self.delta.entry(id).or_default().push(row);}Ok(row)
    }
    pub fn upsert_child(&mut self,id:u64,parent:u32,name:&OsStr,flags:u8)->Result<u32>{
        ensure!(self.live(parent)&&self.is_dir(parent),"索引父目录无效");
        if flags&DIRECTORY!=0{
            let start=self.order.partition_point(|row|self.ids[*row as usize]<id);
            let existing=self.order[start..].iter().take_while(|row|self.ids[**row as usize]==id).chain(self.delta.get(&id).into_iter().flatten()).copied().find(|row|self.is_dir(*row));
            if let Some(row)=existing{
                ensure!(row!=0,"不能移动索引根目录");let mut ancestor=parent;
                for _ in 0..1024{ensure!(ancestor!=row,"目录父节点形成循环");if ancestor==NONE||ancestor==0{break;}ancestor=self.parent[ancestor as usize];}
                let name_id=self.names.intern(name)?;
                let old=self.parent[row as usize];
                if old!=parent{
                    if old!=NONE{let mut current=self.first.get(old);let mut previous=NONE;
                        while current!=NONE{if current==row{if previous==NONE{self.first.replace(old,self.next[row as usize]);}else{self.next[previous as usize]=self.next[row as usize];}break;}previous=current;current=self.next[current as usize];}}
                    self.parent[row as usize]=parent;self.next[row as usize]=self.first.replace(parent,row);
                }
                self.name[row as usize]=name_id;self.flags[row as usize]=flags;return Ok(row);
            }
        }
        if let Some(row)=self.rows_for_id(id).into_iter().find(|row|self.parent[*row as usize]==parent&&self.names.equals(self.name[*row as usize],name)){
            if self.is_dir(row)==(flags&DIRECTORY!=0){self.flags[row as usize]=flags;return Ok(row);}
            let replacement=self.append(id,parent,name,flags)?;self.delete(row);return Ok(replacement);
        }
        self.append(id,parent,name,flags)
    }
    pub fn delete(&mut self,row:u32){if row!=0{self.flags[row as usize]|=DEAD;}}
    pub fn delete_id(&mut self,id:u64){for row in self.rows_for_id(id){self.delete(row);}}
    pub fn reindex(&mut self){
        self.order.clear();
        self.order.extend(self.flags.iter().enumerate().filter(|(_,flags)|**flags&DEAD==0).map(|(row,_)|row as u32));
        let ids=&self.ids;
        self.order.sort_unstable_by_key(|row|ids[*row as usize]);self.order.shrink_to_fit();self.delta.clear();self.delta.shrink_to_fit();self.building=false;
    }
    pub fn link_parents(&mut self,parents:&[u64])->Result<()>{
        ensure!(parents.len()==self.len(),"父目录列长度无效");self.reindex();
        for (row,id) in parents.iter().enumerate().skip(1){self.parent[row]=self.directory_for_id(*id).filter(|p|*p as usize!=row).unwrap_or(NONE);}
        self.rebuild_children();Ok(())
    }
    pub fn rebuild_children(&mut self){
        let rows=self.len();
        self.first.rebuild(&self.flags);
        self.next.clear();self.next.reserve_exact(rows);self.next.resize(rows,NONE);self.next.shrink_to_fit();
        for row in 1..rows{self.next[row]=self.first.replace(self.parent[row],row as u32);}
    }
    pub fn path(&self,root:&Path,row:u32)->Option<PathBuf>{
        if row==0{return Some(root.into());}let mut names=Vec::new();let mut at=row;
        for _ in 0..1024{if at==0{let mut path=root.to_path_buf();for name in names.into_iter().rev(){path.push(&*self.names.get(name));}return Some(path);}
            if !self.live(at){return None;}names.push(self.name[at as usize]);at=self.parent[at as usize];if at==NONE{return None;}}None
    }
    pub fn set_attributes(&mut self,row:u32,size:Option<u64>,modified:Option<u64>){if let Some(attrs)=&mut self.attributes{attrs.size[row as usize]=size.unwrap_or(UNKNOWN);attrs.modified[row as usize]=modified.unwrap_or(UNKNOWN);}}
    pub fn invalidate_id(&mut self,id:u64){for row in self.rows_for_id(id){self.set_attributes(row,None,None);}}
    pub fn apply_exclusions(&mut self,enabled:bool){for row in 1..self.len(){self.flags[row]&=!EXCLUDED;if enabled&&self.flags[row]&DIRECTORY!=0&&excluded_name(self.names.folded(self.name[row])){self.flags[row]|=EXCLUDED;}}}
    pub fn compact(&mut self)->Result<()>{
        let end=self.len() as u32;
        let first_removed=(1..end).find(|row|!self.searchable(*row));
        // Most snapshots contain only live rows and names. Keep their existing
        // string pool instead of temporarily allocating a second full copy.
        if first_removed.is_none(){
            let mut referenced=vec![false;self.names.len()];
            for &name in &self.name{referenced[name as usize]=true;}
            if referenced.into_iter().all(|used|used){
                self.name.shrink_to_fit();
                self.shrink_columns();
                return Ok(());
            }
        }
        let first=first_removed.unwrap_or(end);
        let keep:Vec<_>=(0..first).chain((first.saturating_add(1)..end).filter(|row|self.searchable(*row))).collect();
        let mut remap=vec![NONE;self.len()];for (next,old) in keep.iter().enumerate(){remap[*old as usize]=next as u32;}
        let mut names=Names::new();let mut name_ids=Vec::with_capacity(keep.len());
        for row in &keep{name_ids.push(names.intern(&self.names.get(self.name[*row as usize]))?);}
        for (next,old) in keep.iter().enumerate(){let old=*old as usize;self.ids[next]=self.ids[old];self.flags[next]=self.flags[old];
            self.parent[next]=self.parent.get(old).filter(|p|**p!=NONE).map_or(NONE,|p|remap[*p as usize]);
            if let Some(attrs)=&mut self.attributes{attrs.size[next]=attrs.size[old];attrs.modified[next]=attrs.modified[old];}}
        self.ids.truncate(keep.len());self.flags.truncate(keep.len());self.parent.truncate(keep.len());self.name=name_ids;self.names=names;
        if let Some(attrs)=&mut self.attributes{attrs.size.truncate(keep.len());attrs.modified.truncate(keep.len());}
        self.shrink_columns();
        Ok(())
    }
    fn shrink_columns(&mut self){
        if let Some(attrs)=&mut self.attributes{attrs.size.shrink_to_fit();attrs.modified.shrink_to_fit();}
        self.ids.shrink_to_fit();self.flags.shrink_to_fit();self.parent.shrink_to_fit();self.names.shrink();self.reindex();self.rebuild_children();
    }
    pub fn validate(&mut self)->Result<()>{
        let n=self.len();ensure!(n>0&&n<=MAX_ROWS&&self.parent.len()==n&&self.name.len()==n&&self.flags.len()==n,"快照索引列长度无效");
        ensure!(self.parent[0]==NONE&&self.flags[0]==DIRECTORY,"快照根节点无效");
        ensure!(self.name.iter().all(|id|(*id as usize)<self.names.len()),"快照名称引用无效");
        ensure!(self.names.get(self.name[0]).is_empty()&&self.name.iter().skip(1).all(|id|!self.names.get(*id).is_empty()),"快照空名称无效");
        ensure!(self.flags.iter().all(|f|f&!(DIRECTORY|REPARSE|DEAD|EXCLUDED|BLOCKED)==0),"快照属性无效");
        ensure!(self.parent.iter().enumerate().skip(1).all(|(i,p)|(*p as usize)<n&&*p as usize!=i&&self.flags[*p as usize]&DIRECTORY!=0),"快照父节点无效");
        let mut seen=vec![0u8;n];seen[0]=2;
        for start in 1..n {
            let mut at=start;
            while seen[at]==0 {seen[at]=1;at=self.parent[at] as usize;}
            ensure!(seen[at]==2,"快照目录循环");
            // Walk the same parent links to mark completion without allocating a path per row.
            at=start;
            while seen[at]==1 {seen[at]=2;at=self.parent[at] as usize;}
        }
        drop(seen);
        if let Some(attrs)=&self.attributes{ensure!(attrs.size.len()==n&&attrs.modified.len()==n,"快照属性列长度无效");}
        self.reindex();self.rebuild_children();Ok(())
    }
    pub fn heap_bytes(&self)->usize{self.ids.capacity()*8+self.parent.capacity()*4+self.name.capacity()*4+self.flags.capacity()+
        self.first.bytes()+(self.order.capacity()+self.next.capacity())*4+self.delta.capacity()*40+self.delta.values().map(|v|v.capacity()*4).sum::<usize>()+
        self.names.bytes()+self.attributes.as_ref().map_or(0,|a|(a.size.capacity()+a.modified.capacity())*8)}
}
pub fn excluded_name(name:&str)->bool{matches!(name,".git"|".hg"|".svn"|"node_modules"|"target"|".cache"|"cache"|"caches"|"__pycache__"|".venv"|"venv"|".next"|".nuxt"|".gradle"|".cargo"|".rustup"|".npm"|".pnpm-store"|".yarn"|".m2"|".ivy2"|".tox"|".turbo"|".vs"|"cmakefiles"|"temp"|"tmp")}

#[cfg(test)]mod tests{
    use super::*;
    #[test]fn case_masked_names_round_trip_and_stay_distinct(){
        let words=["abc","ABC","Abc","aBC","Program Files","WINDOWS","x","X","ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789.TXT","中文A.txt","Straße","KELVIN\u{212A}","a.B.c"];
        let mut names=Names::new();let ids:Vec<_>=words.iter().map(|w|names.intern(OsStr::new(w)).unwrap()).collect();
        for (w,id) in words.iter().zip(&ids){
            assert_eq!(&*names.get(*id),OsStr::new(w));assert!(names.equals(*id,OsStr::new(w)));
            assert_eq!(names.folded(*id),w.to_lowercase());assert_eq!(names.intern(OsStr::new(w)).unwrap(),*id);
            for (other,oid) in words.iter().zip(&ids){if oid!=id{assert!(!names.equals(*id,OsStr::new(other)),"{w} vs {other}");}}
        }
        let distinct:std::collections::HashSet<_>=ids.iter().collect();assert_eq!(distinct.len(),words.len());
        let long="A".repeat(200);let id=names.intern(OsStr::new(&long)).unwrap();
        assert_eq!(&*names.get(id),OsStr::new(&long));assert!(names.originals.len()<200);
    }
    #[test]fn incremental_changes_keep_compacted_memory_bounded(){
        for metadata in [false,true]{
            let mut index=Index::new(5,metadata);index.begin_build();
            for id in 10..60_010{index.append(id,0,OsStr::new(&format!("document-{id:08}.txt")),0).unwrap();}
            index.compact().unwrap();let compact=index.heap_bytes();
            for id in 70_000..71_000{index.append(id,0,OsStr::new(&format!("new-document-{id:08}.txt")),0).unwrap();}
            assert!(index.heap_bytes()<compact+compact/4,"incremental columns grew from {compact} to {}",index.heap_bytes());
            assert_eq!(index.rows_for_id(70_999).len(),1);index.validate().unwrap();
            assert!(index.path(Path::new(r"C:\"),index.rows_for_id(70_999)[0]).unwrap().ends_with("new-document-00070999.txt"));
        }
    }
    #[test]fn columns_preserve_aliases_and_parent_renames(){
        let mut index=Index::new(5,false);let dir=index.append(8,0,OsStr::new("中文"),DIRECTORY).unwrap();
        let a=index.append(9,dir,OsStr::new("甲.txt"),0).unwrap();let b=index.append(9,0,OsStr::new("乙.txt"),0).unwrap();index.reindex();
        assert_eq!(index.rows_for_id(9).len(),2);index.name[dir as usize]=index.names.intern(OsStr::new("移动后")).unwrap();
        assert_eq!(index.path(Path::new(r"C:\"),a).unwrap(),PathBuf::from(r"C:\移动后\甲.txt"));
        index.delete(dir);assert!(!index.searchable(a));assert!(index.searchable(b));index.compact().unwrap();assert_eq!(index.len(),2);index.validate().unwrap();
    }
    #[test]fn failed_directory_rename_preserves_both_parent_chains(){
        let mut index=Index::new(5,false);
        let a=index.append(10,0,OsStr::new("A"),DIRECTORY).unwrap();
        let b=index.append(11,0,OsStr::new("B"),DIRECTORY).unwrap();index.reindex();
        assert!(index.upsert_child(10,b,OsStr::new("../bad"),DIRECTORY).is_err());
        assert!(index.upsert_child(10,NONE,OsStr::new("A"),DIRECTORY).is_err());
        assert_eq!(index.parent[a as usize],0);assert!(index.children(0).contains(&a));assert!(index.children(b).is_empty());
    }
    #[test]fn directory_heads_match_dense_links_after_append_move_and_compaction(){
        let mut index=Index::new(5,false);let mut dirs=vec![0];
        for i in 1..258u32{
            let dir=i%16==0||i%64==63||i%64==1;
            let parent=*dirs.last().unwrap();
            let r=index.append(100+i as u64,parent,OsStr::new(&i.to_string()),if dir{DIRECTORY}else{0}).unwrap();
            if dir{dirs.push(r);}
        }
        let check=|index:&Index|{for row in 0..index.len() as u32{
            let mut expected:Vec<_>=(1..index.len() as u32).filter(|child|index.parent[*child as usize]==row&&index.live(*child)).collect();
            let mut actual=index.children(row);expected.sort_unstable();actual.sort_unstable();assert_eq!(actual,expected);
        }};
        index.reindex();check(&index);
        index.upsert_child(100+65,0,OsStr::new("moved"),DIRECTORY).unwrap();check(&index);
        index.compact().unwrap();check(&index);index.validate().unwrap();check(&index);
        assert!(index.first.bytes()<index.len()*4);
    }
    #[test]fn ancestor_aliases_are_recognized_by_identity(){
        let mut index=Index::new(5,false);let a=index.append(8,0,OsStr::new("a"),DIRECTORY).unwrap();let b=index.append(9,a,OsStr::new("b"),DIRECTORY).unwrap();index.reindex();
        for id in [5,8,9]{assert!(index.aliases_ancestor(b,id),"{id}");}
        assert!(!index.aliases_ancestor(a,9));assert!(!index.aliases_ancestor(b,10));assert!(!index.aliases_ancestor(NONE,5));
    }
    #[test]fn exclusion_prunes_descendants_and_metadata_cost_is_optional(){
        let mut index=Index::new(5,false);let dir=index.append(6,0,OsStr::new("node_modules"),DIRECTORY).unwrap();index.append(7,dir,OsStr::new("x"),0).unwrap();
        index.apply_exclusions(true);assert!(!index.searchable(2));assert!(index.searchable(1));index.compact().unwrap();assert_eq!(index.len(),2);assert!(index.attributes.is_none());
        let mut with=Index::new(5,true);with.append(8,0,OsStr::new("empty"),0).unwrap();with.set_attributes(1,Some(0),Some(0));assert_eq!(with.attributes.unwrap().size[1],0);
    }
    #[test]fn snapshot_graph_validation_rejects_cycles_and_bad_names(){
        let mut index=Index::new(5,false);index.append(6,0,OsStr::new("a"),DIRECTORY).unwrap();index.append(7,1,OsStr::new("b"),DIRECTORY).unwrap();
        index.parent[1]=2;assert!(index.validate().is_err());assert!(index.names.intern(OsStr::new("../bad")).is_err());
    }
    #[test]fn snapshot_accepts_forward_parent_chains_and_reuses_child_links(){
        let mut index=Index::new(5,false);
        for row in 1..=512 {index.append(5+row,0,OsStr::new("folder"),DIRECTORY).unwrap();}
        for row in 1..512 {index.parent[row]=(row+1) as u32;}
        index.validate().unwrap();
        let buffers=(index.first.heads.as_ptr(),index.next.as_ptr());
        index.rebuild_children();
        assert_eq!(buffers,(index.first.heads.as_ptr(),index.next.as_ptr()));
        assert_eq!(index.children(0),[512]);
        assert_eq!(index.children(512),[511]);
    }
}
