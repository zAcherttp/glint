#[test]
#[ignore]
fn spawn_cost() {
    let mut buf = vec![0.0f32; 200 * 120];
    let t = std::time::Instant::now();
    for _ in 0..200 {
        glintfx::render::par_rows(&mut buf, 200, |y, row| {
            for v in row.iter_mut() {
                *v += y as f32;
            }
        });
    }
    println!("par_rows trivial: {:.3} ms per call", t.elapsed().as_secs_f64() * 1000.0 / 200.0);
}
