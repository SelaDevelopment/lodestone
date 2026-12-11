use crate::proto::Rd;
use anyhow::{Result, bail};

/// Text component reduced to what the bots need.
enum Node {
    Text(String),
    Comp {
        text: Option<String>,
        translate: Option<String>,
        with: Vec<Node>,
        extra: Vec<Node>,
    },
    Other,
}

/// Reads a network NBT text component and returns its plain text.
pub fn component_text(r: &mut Rd) -> Result<String> {
    let tag = r.u8()?;
    let node = read(r, tag, 0)?;
    let mut out = String::new();
    render(&node, &mut out);
    Ok(out)
}

fn nbt_str(r: &mut Rd) -> Result<String> {
    let n = r.u16()? as usize;
    Ok(String::from_utf8_lossy(r.take(n)?).into_owned())
}

/// Reads a list's element tag and length. Every element but TAG_End takes at
/// least one byte, so longer lists cannot be real. Lists of TAG_End must be
/// empty, as in vanilla, or a huge count would loop without reading anything.
fn list_header(r: &mut Rd) -> Result<(u8, usize)> {
    let et = r.u8()?;
    let n = r.i32()?.max(0) as usize;
    if et == 0 && n > 0 {
        bail!("nbt list of end tags");
    }
    if n > r.left() {
        bail!("nbt list longer than the packet");
    }
    Ok((et, n))
}

fn read(r: &mut Rd, tag: u8, depth: u32) -> Result<Node> {
    if depth > 64 {
        bail!("nbt nested too deep");
    }
    Ok(match tag {
        8 => Node::Text(nbt_str(r)?),
        9 => {
            let (et, n) = list_header(r)?;
            if et == 10 || et == 8 {
                let mut v = Vec::with_capacity(n.min(256));
                for _ in 0..n {
                    v.push(read(r, et, depth + 1)?);
                }
                Node::Comp {
                    text: None,
                    translate: None,
                    with: Vec::new(),
                    extra: v,
                }
            } else {
                for _ in 0..n {
                    skip(r, et, depth + 1)?;
                }
                Node::Other
            }
        }
        10 => {
            let (mut text, mut translate, mut with, mut extra) =
                (None, None, Vec::new(), Vec::new());
            loop {
                let t = r.u8()?;
                if t == 0 {
                    break;
                }
                let key = nbt_str(r)?;
                match (key.as_str(), t) {
                    ("text", 8) => text = Some(nbt_str(r)?),
                    ("translate", 8) => translate = Some(nbt_str(r)?),
                    ("with", 9) | ("extra", 9) => {
                        let list = match read(r, 9, depth + 1)? {
                            Node::Comp { extra, .. } => extra,
                            _ => Vec::new(),
                        };
                        if key == "with" {
                            with = list;
                        } else {
                            extra = list;
                        }
                    }
                    _ => skip(r, t, depth + 1)?,
                }
            }
            Node::Comp {
                text,
                translate,
                with,
                extra,
            }
        }
        _ => {
            skip(r, tag, depth)?;
            Node::Other
        }
    })
}

fn skip(r: &mut Rd, tag: u8, depth: u32) -> Result<()> {
    if depth > 64 {
        bail!("nbt nested too deep");
    }
    match tag {
        0 => {}
        1 => drop(r.take(1)?),
        2 => drop(r.take(2)?),
        3 | 5 => drop(r.take(4)?),
        4 | 6 => drop(r.take(8)?),
        7 => {
            let n = r.i32()?.max(0) as usize;
            r.take(n)?;
        }
        8 => {
            let n = r.u16()? as usize;
            r.take(n)?;
        }
        9 => {
            let (et, n) = list_header(r)?;
            for _ in 0..n {
                skip(r, et, depth + 1)?;
            }
        }
        10 => loop {
            let t = r.u8()?;
            if t == 0 {
                break;
            }
            let n = r.u16()? as usize;
            r.take(n)?;
            skip(r, t, depth + 1)?;
        },
        11 => {
            let n = r.i32()?.max(0) as usize;
            r.take(n.saturating_mul(4))?;
        }
        12 => {
            let n = r.i32()?.max(0) as usize;
            r.take(n.saturating_mul(8))?;
        }
        _ => bail!("bad nbt tag {tag}"),
    }
    Ok(())
}

fn render(n: &Node, out: &mut String) {
    match n {
        Node::Text(s) => out.push_str(s),
        Node::Other => {}
        Node::Comp {
            text,
            translate,
            with,
            extra,
        } => {
            if let Some(t) = text {
                out.push_str(t);
            } else if let Some(k) = translate {
                let args: Vec<String> = with
                    .iter()
                    .map(|a| {
                        let mut s = String::new();
                        render(a, &mut s);
                        s
                    })
                    .collect();
                out.push_str(&translate_key(k, &args));
            }
            for e in extra {
                render(e, out);
            }
        }
    }
}

fn translate_key(key: &str, a: &[String]) -> String {
    let g = |i: usize| a.get(i).map(String::as_str).unwrap_or("");
    match key {
        "chat.type.text" => format!("<{}> {}", g(0), g(1)),
        "chat.type.announcement" => format!("[{}] {}", g(0), g(1)),
        "chat.type.emote" => format!("* {} {}", g(0), g(1)),
        "multiplayer.player.joined" => format!("{} joined the game", g(0)),
        "multiplayer.player.left" => format!("{} left the game", g(0)),
        "commands.message.display.incoming" => format!("{} whispers to you: {}", g(0), g(1)),
        _ if a.is_empty() => key.to_string(),
        _ => format!("{key} {}", a.join(" ")),
    }
}

/// Pulls readable text out of a JSON text component, used by login disconnects.
pub fn json_text(s: &str) -> String {
    match serde_json::from_str::<serde_json::Value>(s) {
        Ok(v) => {
            let mut out = String::new();
            json_walk(&v, &mut out);
            out
        }
        Err(_) => s.to_string(),
    }
}

fn json_walk(v: &serde_json::Value, out: &mut String) {
    use serde_json::Value::*;
    match v {
        String(s) => out.push_str(s),
        Array(a) => a.iter().for_each(|x| json_walk(x, out)),
        Object(o) => {
            if let Some(String(t)) = o.get("text") {
                out.push_str(t);
            } else if let Some(String(k)) = o.get("translate") {
                out.push_str(k);
            }
            if let Some(e) = o.get("extra") {
                json_walk(e, out);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(b: &mut Vec<u8>, v: &str) {
        b.extend_from_slice(&(v.len() as u16).to_be_bytes());
        b.extend_from_slice(v.as_bytes());
    }

    #[test]
    fn plain_string_component() {
        let mut b = vec![8];
        s(&mut b, "hello");
        assert_eq!(component_text(&mut Rd::new(&b)).unwrap(), "hello");
    }

    #[test]
    fn translated_join_message() {
        let mut b = vec![10, 8];
        s(&mut b, "translate");
        s(&mut b, "multiplayer.player.joined");
        b.push(1);
        s(&mut b, "bold");
        b.push(1);
        b.extend_from_slice(&[9]);
        s(&mut b, "with");
        b.push(10);
        b.extend_from_slice(&1i32.to_be_bytes());
        b.push(8);
        s(&mut b, "text");
        s(&mut b, "Steve");
        b.push(0);
        b.push(0);
        let mut r = Rd::new(&b);
        assert_eq!(component_text(&mut r).unwrap(), "Steve joined the game");
        assert_eq!(r.left(), 0);
    }

    #[test]
    fn huge_lists_fail_fast() {
        // A list of i32::MAX end tags, read and skipped.
        let ends = [9u8, 0, 0x7f, 0xff, 0xff, 0xff];
        assert!(component_text(&mut Rd::new(&ends)).is_err());
        let mut b = vec![10, 9];
        s(&mut b, "other");
        b.extend_from_slice(&ends[1..]);
        assert!(component_text(&mut Rd::new(&b)).is_err());
        // A list of i32::MAX bytes in a few bytes of packet.
        let bytes = [9u8, 1, 0x7f, 0xff, 0xff, 0xff, 0];
        assert!(component_text(&mut Rd::new(&bytes)).is_err());
        // Empty lists of end tags are normal.
        let empty = [9u8, 0, 0, 0, 0, 0];
        assert_eq!(component_text(&mut Rd::new(&empty)).unwrap(), "");
    }
}
