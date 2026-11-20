use parking_lot::Mutex;
use rand::Rng;
use rand::seq::SliceRandom;
use rustc_hash::FxHashSet;

const ADJ: &[&str] = &[
    "Dark", "Silent", "Happy", "Crazy", "Epic", "Shadow", "Golden", "Frozen", "Lazy", "Swift",
    "Tiny", "Mega", "Lucky", "Sneaky", "Wild", "Cosmic", "Red", "Blue", "Iron", "Mystic", "Toxic",
    "Pixel", "Cyber", "Rusty", "Salty", "Sleepy", "Angry", "Brave", "Noble", "Rapid",
];
const NOUN: &[&str] = &[
    "Wolf", "Miner", "Creeper", "Fox", "Dragon", "Ninja", "Gamer", "Knight", "Panda", "Builder",
    "Slayer", "Tiger", "Ghost", "Pickaxe", "Steve", "Hunter", "Wizard", "Blaze", "Otter", "Falcon",
    "Golem", "Crafter", "Sniper", "Pirate", "Cookie", "Taco", "Potato", "Raven", "Bear", "Shark",
];
const FIRST: &[&str] = &[
    "alex", "sam", "max", "leo", "mia", "noah", "liam", "emma", "zoe", "jake", "ben", "lily",
    "omer", "dan", "nina", "kai", "luca", "ella", "finn", "ava", "tom", "yuki", "ivan", "sara",
];

/// Makes unique, realistic looking usernames.
#[derive(Default)]
pub struct Names {
    used: Mutex<FxHashSet<String>>,
}

impl Names {
    pub fn next(&self, rng: &mut impl Rng) -> String {
        let mut used = self.used.lock();
        loop {
            let name = random_name(rng);
            if name.len() >= 3 && name.len() <= 16 && used.insert(name.to_lowercase()) {
                return name;
            }
        }
    }

    /// Frees a name so a later session may reuse it.
    pub fn release(&self, name: &str) {
        self.used.lock().remove(&name.to_lowercase());
    }
}

fn pick<'a>(rng: &mut impl Rng, l: &[&'a str]) -> &'a str {
    l.choose(rng).copied().unwrap_or("Player")
}

fn random_name(rng: &mut impl Rng) -> String {
    let num = |rng: &mut dyn rand::RngCore| match rng.gen_range(0..4) {
        0 => String::new(),
        1 => rng.gen_range(1..100).to_string(),
        2 => rng.gen_range(2000..2016).to_string(),
        _ => rng.gen_range(100..1000).to_string(),
    };
    match rng.gen_range(0..7) {
        0 => format!("{}{}{}", pick(rng, ADJ), pick(rng, NOUN), num(rng)),
        1 => format!("{}_{}", pick(rng, ADJ), pick(rng, NOUN)),
        2 => format!("xX{}{}Xx", pick(rng, ADJ), pick(rng, NOUN)),
        3 => format!("{}{}", pick(rng, FIRST), num(rng)),
        4 => format!("{}_{}", pick(rng, FIRST), pick(rng, NOUN).to_lowercase()),
        5 => format!("The{}{}", pick(rng, NOUN), num(rng)),
        _ => format!("{}{}", pick(rng, NOUN).to_lowercase(), pick(rng, FIRST)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::SeedableRng;

    #[test]
    fn names_are_valid_and_unique() {
        let n = Names::default();
        let mut rng = rand::rngs::SmallRng::seed_from_u64(1);
        let mut seen = FxHashSet::default();
        for _ in 0..2000 {
            let s = n.next(&mut rng);
            assert!((3..=16).contains(&s.len()), "{s}");
            assert!(
                s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'),
                "{s}"
            );
            assert!(seen.insert(s.to_lowercase()));
        }
    }
}
