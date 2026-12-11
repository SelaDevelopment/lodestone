use rand::Rng;
use rand::seq::SliceRandom;
use std::collections::VecDeque;

const GREET: &[&str] = &[
    "hi",
    "hey",
    "hello",
    "yo",
    "hey all",
    "hello everyone",
    "sup",
    "o/",
    "hey guys",
    "heyo",
];
const WELCOME: &[&str] = &[
    "wb",
    "welcome back",
    "hey {player}",
    "hi {player}",
    "yo {player}",
    "welcome {player}",
];
const REPLY: &[&str] = &[
    "yeah?",
    "what",
    "hey {player}",
    "sup {player}",
    "one sec",
    "busy rn",
    "sure",
    "lol",
    "no",
    "maybe",
    "where are you",
    "ok",
    "ty",
    "np",
    "coming",
    "huh",
    "?",
    "im at {x} {z}",
];
const TALK: &[&str] = &[
    "anyone wanna trade?",
    "where is spawn",
    "lag?",
    "lol",
    "gg",
    "who wants to team up",
    "this server is nice",
    "anyone got food",
    "anyone online?",
    "nice",
    "bruh",
    "lmao",
    "brb",
    "back",
    "that was close",
    "anyone near {x} {z}?",
    "what version is this",
    "i love this place",
    "can someone help me",
    "who built that tower",
    "night soon",
    "i found a village",
    "xd",
    "{player} where are you",
    "{player} come here",
    "thanks {player}",
    "{player} lol",
    "ok",
    "same",
    "true",
    "idk",
    "maybe later",
    "almost done",
    "this cave is huge",
    "any admins on?",
    "first time here",
];
const COMMANDS: &[&str] = &[
    "/list",
    "/help",
    "/msg {player} hey",
    "/me waves",
    "/tell {player} hi",
    "/me is afk",
];

/// Share of messages that are commands.
const COMMAND_RATIO: f64 = 0.15;

/// True for names a real account can have. Names come from the server, and
/// one starting with / would turn a message like "{player} lol" into a command.
fn valid_name(s: &str) -> bool {
    (1..=16).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// What the chat brain needs from the bot.
pub struct Ctx<'a, R: Rng> {
    pub tick: u64,
    pub me: &'a str,
    pub pos: [f64; 3],
    pub rng: &'a mut R,
    pub random_player: &'a dyn Fn(&mut dyn rand::RngCore) -> Option<String>,
}

/// Decides when one bot talks and what it says.
pub struct Chat {
    enabled: bool,
    mean_ticks: f64,
    next_say: u64,
    queue: VecDeque<(u64, String)>,
    last_reply: u64,
}

impl Chat {
    /// Chat is off when there is no average time between messages.
    pub fn new(mean_secs: Option<f64>, rng: &mut impl Rng) -> Self {
        let mean_ticks = mean_secs.unwrap_or(0.0) * 20.0 / rng.gen_range(0.3..2.5);
        let mut c = Self {
            enabled: mean_secs.is_some(),
            mean_ticks,
            next_say: 0,
            queue: VecDeque::new(),
            last_reply: 0,
        };
        c.next_say = c.wait(rng);
        c
    }

    fn wait(&self, rng: &mut impl Rng) -> u64 {
        let u: f64 = rng.gen_range(1e-6..1.0);
        (-u.ln() * self.mean_ticks) as u64 + 20
    }

    /// True while the bot is typing. Players stand still then.
    pub fn typing(&self, tick: u64) -> bool {
        self.queue
            .front()
            .is_some_and(|(due, _)| *due > tick && due - tick < 200)
    }

    fn type_out<R: Rng>(&mut self, c: &mut Ctx<R>, template: &str) {
        if !self.enabled {
            return;
        }
        let msg = humanize(&fill(template, c), c.rng);
        let typing = (msg.len() as f64 / c.rng.gen_range(4.0..9.0) * 20.0) as u64;
        let start = self.queue.back().map_or(c.tick, |(d, _)| (*d).max(c.tick));
        if self.queue.len() < 4 && !msg.is_empty() {
            self.queue
                .push_back((start + c.rng.gen_range(10..40) + typing, msg));
        }
    }

    pub fn on_spawn<R: Rng>(&mut self, c: &mut Ctx<R>) {
        if c.rng.gen_bool(0.4) {
            let g = *GREET.choose(c.rng).unwrap();
            self.type_out(c, g);
        }
    }

    /// Someone joined. About two bots welcome each newcomer.
    pub fn on_join<R: Rng>(&mut self, c: &mut Ctx<R>, who: &str, online: usize) {
        if who != c.me && valid_name(who) && c.rng.gen_bool((2.0 / online.max(1) as f64).min(0.5)) {
            let w = WELCOME.choose(c.rng).unwrap().replace("{player}", who);
            self.type_out(c, &w);
        }
    }

    /// Answers when mentioned, at most once every 20 seconds.
    pub fn on_message<R: Rng>(&mut self, c: &mut Ctx<R>, from: &str, text: &str) {
        if from == c.me || !valid_name(from) || c.tick < self.last_reply + 400 {
            return;
        }
        if text.to_lowercase().contains(&c.me.to_lowercase()) && c.rng.gen_bool(0.6) {
            self.last_reply = c.tick;
            let r = REPLY.choose(c.rng).unwrap().replace("{player}", from);
            self.type_out(c, &r);
        }
    }

    /// Returns a message once it is fully typed.
    pub fn tick<R: Rng>(&mut self, c: &mut Ctx<R>) -> Option<String> {
        if !self.enabled {
            return None;
        }
        if c.tick >= self.next_say {
            self.next_say = c.tick + self.wait(c.rng);
            let list = if c.rng.gen_bool(COMMAND_RATIO) {
                COMMANDS
            } else {
                TALK
            };
            let t = *list.choose(c.rng).unwrap();
            self.type_out(c, t);
        }
        match self.queue.front() {
            Some((due, _)) if *due <= c.tick => self.queue.pop_front().map(|(_, m)| m),
            _ => None,
        }
    }
}

fn fill<R: Rng>(t: &str, c: &mut Ctx<R>) -> String {
    let mut s = t.to_string();
    if s.contains("{player}") {
        let p = (c.random_player)(c.rng)
            .filter(|p| p != c.me && valid_name(p))
            .unwrap_or_else(|| "guys".into());
        s = s.replace("{player}", &p);
    }
    s.replace("{x}", &(c.pos[0] as i64).to_string())
        .replace("{z}", &(c.pos[2] as i64).to_string())
}

/// Adds the small typos and style changes people make.
fn humanize(s: &str, rng: &mut impl Rng) -> String {
    if s.starts_with('/') {
        return s
            .chars()
            .filter(|c| (' '..='~').contains(c))
            .take(256)
            .collect();
    }
    let mut out = s.to_string();
    if rng.gen_bool(0.25) {
        let mut ch = out.chars();
        if let Some(f) = ch.next() {
            out = f.to_uppercase().collect::<String>() + ch.as_str();
        }
    }
    if out.len() > 4 && rng.gen_bool(0.08) {
        let i = rng.gen_range(1..out.len() - 1);
        if out.is_char_boundary(i) && out.is_char_boundary(i + 1) {
            out.remove(i);
        }
    }
    if rng.gen_bool(0.05) {
        out.push_str(["!", "?", " :)", " xd", " lol"].choose(rng).unwrap());
    }
    out.chars()
        .filter(|c| (' '..='~').contains(c))
        .take(256)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::SeedableRng;

    #[test]
    fn messages_are_legal_chat() {
        let mut rng = rand::rngs::SmallRng::seed_from_u64(7);
        let mut chat = Chat::new(Some(1.0), &mut rng);
        let other = |_: &mut dyn rand::RngCore| Some("Other".to_string());
        let mut got = 0;
        for tick in 0..20_000 {
            let mut c = Ctx {
                tick,
                me: "Me",
                pos: [1.0, 64.0, -5.0],
                rng: &mut rng,
                random_player: &other,
            };
            if let Some(m) = chat.tick(&mut c) {
                assert!(!m.is_empty() && m.len() <= 256);
                assert!(m.chars().all(|c| (' '..='~').contains(&c)));
                assert!(!m.contains('{'));
                got += 1;
            }
        }
        assert!(got > 10);
    }

    #[test]
    fn server_names_cannot_make_commands() {
        let mut rng = rand::rngs::SmallRng::seed_from_u64(3);
        let mut chat = Chat::new(Some(1.0), &mut rng);
        let evil = |_: &mut dyn rand::RngCore| Some("/op Attacker".to_string());
        for tick in 0..20_000 {
            let mut c = Ctx {
                tick,
                me: "Me",
                pos: [0.0; 3],
                rng: &mut rng,
                random_player: &evil,
            };
            chat.on_join(&mut c, "/op Attacker", 1);
            chat.on_message(&mut c, "/op Attacker", "hey Me");
            if let Some(m) = chat.tick(&mut c) {
                assert!(!m.contains("op Attacker"), "{m}");
            }
        }
        assert!(valid_name("Steve_99") && !valid_name("/op") && !valid_name("a b"));
    }
}
