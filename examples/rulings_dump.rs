//! Dump page rulings as JSON lines: `rulings_dump <pdf> <page,page,...>` prints
//! one line per page: {"page","w","h","rot","s":[[x1,y1,x2,y2,kind],...]} in top-left points.
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let buf = std::fs::read(&a[1]).expect("read pdf");
    let pages: Vec<u32> = a[2]
        .split(',')
        .filter(|s| !s.is_empty())
        .map(|s| s.parse().unwrap())
        .collect();
    match pdf_inspector::extract_page_rulings_mem(&buf, &pages) {
        Ok(ps) => {
            for p in ps {
                let segs: Vec<String> = p
                    .segments
                    .iter()
                    .map(|s| {
                        format!(
                            "[{:.2},{:.2},{:.2},{:.2},{}]",
                            s.x1, s.y1, s.x2, s.y2, s.kind
                        )
                    })
                    .collect();
                println!(
                    "{{\"page\":{},\"w\":{:.2},\"h\":{:.2},\"rot\":{},\"s\":[{}]}}",
                    p.page,
                    p.width,
                    p.height,
                    p.rotated,
                    segs.join(",")
                );
            }
        }
        Err(e) => {
            eprintln!("error: {e}");
            std::process::exit(2);
        }
    }
}
