use std::path::Path;

fn main() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    let s = jack_tools::workspace_scan::Scanner::default();
    let mut v = Vec::new();
    for _ in 0..7 {
        let t = std::time::Instant::now();
        let g = s.begin(&root).expect("refused on time");
        s.finish(g);
        v.push(t.elapsed().as_millis());
    }
    v.sort();
    println!("TIMES {:?} median {}", v, v[v.len() / 2]);
}
