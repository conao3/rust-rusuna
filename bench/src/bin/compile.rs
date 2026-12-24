use rusuna::{Schema, Session};
use serde_json::json;
use std::fmt::Write;
use std::time::Instant;

const TABLES: usize = 500;
const COLUMNS: usize = 12;
const RUNS: usize = 15;

fn sdl() -> String {
    let mut sdl = String::new();
    let mut query = String::from("type Query {\n");
    for table in 0..TABLES {
        let next = (table + 1) % TABLES;
        writeln!(
            sdl,
            "type T{table} @table(name: \"t{table}\") @primary_key(columns: [\"id\"])\n  @permission(role: \"user\", allow_aggregations: true, columns: [\"id\", \"c1\", \"c2\"], where: {{c1: {{_eq: \"$user_id\"}}}}) {{\n  id: Int!"
        )
        .unwrap();
        for column in 1..COLUMNS {
            writeln!(
                sdl,
                "  c{column}: {}",
                if column % 2 == 0 { "String" } else { "Int" }
            )
            .unwrap();
        }
        writeln!(
            sdl,
            "  next: T{next} @relation(columns: [\"c1\"], references: [\"id\"])\n  previous: [T{next}!]! @relation(columns: [\"id\"], references: [\"c1\"])\n}}"
        )
        .unwrap();
        writeln!(
            query,
            "  t{table}: [T{table}!]! @list\n  t{table}_aggregate: T{table}_aggregate! @aggregate(target: \"T{table}\")"
        )
        .unwrap();
    }
    query.push_str("}\n");
    sdl + &query
}

fn median(mut samples: Vec<f64>) -> (f64, f64, f64) {
    samples.sort_by(f64::total_cmp);
    (
        samples[samples.len() / 2],
        samples[0],
        samples[samples.len() - 1],
    )
}

fn measure<T>(name: &str, mut run: impl FnMut() -> T) -> T {
    let mut samples = Vec::with_capacity(RUNS);
    let mut last = None;
    for _ in 0..RUNS {
        let start = Instant::now();
        last = Some(run());
        samples.push(start.elapsed().as_secs_f64() * 1000.0);
    }
    let (median, min, max) = median(samples);
    println!("{name:<34} median {median:>9.3} ms  min {min:>9.3} ms  max {max:>9.3} ms");
    last.unwrap()
}

fn main() {
    let sdl = sdl();
    println!(
        "{TABLES} tables, {COLUMNS} columns each, {} bytes of SDL, {RUNS} runs",
        sdl.len()
    );
    let schema = measure("Schema::from_sdl", || Schema::from_sdl(&sdl).unwrap());
    let user = Session::from_json("user", &json!({"user_id": 7})).unwrap();
    let admin = Session::new("admin");
    let query = "query ($limit: Int) { t0(limit: $limit, where: {c1: {_gt: 3}}, order_by: [{id: asc}]) { id c1 c2 next { id c1 next { id } } previous(limit: 5) { id c2 } } t0_aggregate { aggregate { count } } }";
    let variables = json!({"limit": 20});
    measure("compile as admin, first root type", || {
        schema.compile(query, &variables, None, &admin).unwrap()
    });
    measure("compile as user, first root type", || {
        schema.compile(query, &variables, None, &user).unwrap()
    });
    let last = query.replace("t0", &format!("t{}", TABLES - 1));
    measure("compile as user, last root type", || {
        schema.compile(&last, &variables, None, &user).unwrap()
    });
    measure("expanded_sdl(admin)", || {
        schema.expanded_sdl("admin").unwrap().len()
    });
    measure("expanded_sdl(user)", || {
        schema.expanded_sdl("user").unwrap().len()
    });
}
