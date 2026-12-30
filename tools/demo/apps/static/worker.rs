// Load once. In the guest, wait for an explicit local job after restoration.
// The process comparison drives the same state transitions over stdio.
use std::fs::{self, File};
use std::io::{self, BufRead, Read};
use std::time::Duration;

fn nonce() -> String {
    let mut bytes = [0; 16];
    File::open("/dev/urandom")
        .unwrap()
        .read_exact(&mut bytes)
        .unwrap();
    format!("{:032x}", u128::from_ne_bytes(bytes))
}

fn publish(name: &str, data: &str) {
    fs::write("pending", data).unwrap();
    fs::rename("pending", name).unwrap();
}

// The mixed demo supplies three synthetic line items as decimal cents.
fn document(row: String, text: &str) -> String {
    let items: Vec<u32> = text.lines().map(|s| s.parse().unwrap()).collect();
    assert!(items.len() == 3 && items.iter().all(|&v| v <= 10000));
    let total: u32 = items.iter().sum();
    format!(r#"{},"total":{total}}}"#, row.strip_suffix('}').unwrap())
}

fn main() {
    // The benchmark launches the same executable in a private fixture directory.
    // The guest launcher supplies an empty environment.
    let stdio = std::env::var_os("NANOVM_DEMO_STDIO").as_deref() == Some("1".as_ref());
    let path = if stdio {
        "fixture.txt"
    } else {
        "/data/fixture.txt"
    };
    let fixture = fs::read_to_string(path).unwrap();
    let fixture = fixture.trim();
    assert!(fixture.chars().all(|c| c.is_ascii_alphanumeric()));
    let seed = nonce();
    let row = |count: u64| {
        format!(
            r#"{{"fixture":"{fixture}","seed":"{seed}","count":{count},"nonce":"{}"}}"#,
            nonce()
        )
    };
    if stdio {
        let mut count = 0;
        for line in io::stdin().lock().lines() {
            let request = line.unwrap();
            if let Some(text) = request.strip_prefix("/document/") {
                count += 1;
                println!("{}", document(row(count), &text.replace(',', "\n")));
                continue;
            }
            match request.as_str() {
                "/memory" => {
                    let data = fs::read_to_string("/proc/self/smaps_rollup").unwrap();
                    println!("{:?}", data);
                    continue;
                }
                "/reset" => count = 0,
                "/" => (),
                "/work" => count += 1,
                _ => panic!("unknown request"),
            }
            println!("{}", row(count));
        }
        return;
    }
    publish("ready", &row(0));
    let mut ack = String::new();
    let mut count = 0;
    loop {
        if let Ok(id) = fs::read_to_string("/run/nanovm/fork_id") {
            if id != ack {
                publish("fork-ack", &id);
                ack = id;
            }
        }
        if std::path::Path::new(&format!("job{}", count + 1)).exists() {
            count += 1;
            publish(&format!("out{count}"), &row(count));
        } else if count == 0 && std::path::Path::new("document1").exists() {
            // The host atomically renames the complete mixed input into place.
            count = 1;
            let data = fs::read_to_string("document1").unwrap();
            publish("out1", &document(row(count), &data));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}
