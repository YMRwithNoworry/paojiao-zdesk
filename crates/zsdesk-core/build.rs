use std::{collections::BTreeMap,fs,path::PathBuf};
fn main(){
    println!("cargo:rerun-if-changed=resources/strings.en.json");
    let source=fs::read_to_string("resources/strings.en.json").expect("English text catalog");
    let entries:BTreeMap<String,String>=serde_json::from_str(&source).expect("valid English text catalog");
    // One packed text blob plus end offsets, searched in byte (BTreeMap) order.
    // A string `match` over the catalog compiles to tens of kilobytes of comparisons.
    let (mut blob,mut ends)=(String::new(),Vec::new());
    for(zh,en)in &entries{
        assert!(!zh.is_empty()&&!en.trim().is_empty(),"empty translation");
        blob.push_str(zh);ends.push(blob.len() as u32);blob.push_str(en);ends.push(blob.len() as u32);
    }
    assert!(blob.len()<u32::MAX as usize,"English text catalog too large");
    let mut output=format!("static ENGLISH_TEXT:&str={blob:?};\nstatic ENGLISH_ENDS:[u32;{}]={ends:?};\n",ends.len());
    output.push_str(r#"fn english_entry(index:usize)->(&'static str,&'static str){
    let start=if index==0{0}else{ENGLISH_ENDS[2*index-1] as usize};let middle=ENGLISH_ENDS[2*index] as usize;
    (&ENGLISH_TEXT[start..middle],&ENGLISH_TEXT[middle..ENGLISH_ENDS[2*index+1] as usize])
}
fn english(value:&str)->Option<&'static str>{
    let (mut low,mut high)=(0usize,ENGLISH_ENDS.len()/2);
    while low<high{
        let mid=low+(high-low)/2;let (zh,en)=english_entry(mid);
        match zh.as_bytes().cmp(value.as_bytes()){
            std::cmp::Ordering::Less=>low=mid+1,std::cmp::Ordering::Greater=>high=mid,std::cmp::Ordering::Equal=>return Some(en),
        }
    }
    None
}
#[macro_export]
macro_rules! tr_format{
"#);
    for(zh,en)in &entries{
        output.push_str(&format!("({zh:?})=>{{{{if $crate::i18n::is_english(){{format!({en:?})}}else{{format!({zh:?})}}}}}};\n"));
        output.push_str(&format!("({zh:?}, $($args:tt)*)=>{{{{if $crate::i18n::is_english(){{format!({en:?},$($args)*)}}else{{format!({zh:?},$($args)*)}}}}}};\n"));
    }
    output.push_str("($($unknown:tt)*)=>{compile_error!(\"Missing localized format catalog entry\")};\n}\n");
    fs::write(PathBuf::from(std::env::var_os("OUT_DIR").unwrap()).join("translations.rs"),output).expect("generated translations");
}
