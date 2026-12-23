use std::io;

/// Reads a number.
fn parse(input: &str) -> Option<u32> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
    }
    trimmed.parse::<u32>().ok()
}

fn report(n: Option<u32>) {
    match n {
        Some(n) => println!("{n}"),
        None => println!("nothing"),
    }
}

fn main() -> io::Result<()> {
    let mut line = String::new();
    io::stdin().read_line(&mut line)?;
    report(parse(&line));
    Ok(())
}
