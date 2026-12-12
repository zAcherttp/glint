//! `cargo test --release --test pool_overhead -- --ignored --nocapture`: fixed cost of one parallel pass.
#[test]
#[ignore]
fn empty_pass_cost() {
    let mut buf = vec![0u32; 240 * 140];
    for _ in 0..200 {
        glintfx::render::par_rows(&mut buf, 240, |_, r| r[0] = 1);
    }
    let t = std::time::Instant::now();
    let n = 5000;
    for _ in 0..n {
        glintfx::render::par_rows(&mut buf, 240, |_, r| r[0] = r[0].wrapping_add(1));
    }
    println!("empty 240x140 pass: {:.1} us", t.elapsed().as_secs_f64() * 1e6 / n as f64);
}
