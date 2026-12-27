//! The launcher's folders: a name and the apps in it, in the order they were
//! put in. Kept in the launcher's own files as text, one folder per line:
//! the name, then the apps (`package/activity`), separated by tabs.

#[derive(Debug, Default, PartialEq)]
pub struct Folders(Vec<(String, Vec<String>)>);

impl Folders {
    pub fn parse(text: &str) -> Self {
        Folders(
            text.lines()
                .filter_map(|line| {
                    let mut parts = line.split('\t');
                    let name = parts.next()?.trim().to_owned();
                    let apps: Vec<String> = parts.filter(|p| !p.is_empty()).map(str::to_owned).collect();
                    (!name.is_empty() && !apps.is_empty()).then_some((name, apps))
                })
                .collect(),
        )
    }

    pub fn to_text(&self) -> String {
        self.0.iter().map(|(name, apps)| format!("{name}\t{}\n", apps.join("\t"))).collect()
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn name(&self, i: usize) -> &str {
        &self.0[i].0
    }

    pub fn apps(&self, i: usize) -> &[String] {
        &self.0[i].1
    }

    /// The folder `app` is in.
    pub fn folder_of(&self, app: &str) -> Option<usize> {
        self.0.iter().position(|(_, apps)| apps.iter().any(|a| a == app))
    }

    /// A new, empty folder "<base> <n>" (it gets an app right away); its index.
    pub fn create(&mut self, base: &str) -> usize {
        let n = (1..).find(|n| !self.0.iter().any(|(name, _)| *name == format!("{base} {n}"))).unwrap_or(1);
        self.0.push((format!("{base} {n}"), Vec::new()));
        self.0.len() - 1
    }

    /// Moves `app` into folder `i` (out of any other one).
    pub fn put(&mut self, app: &str, i: usize) {
        self.take_out_only(app);
        if let Some((_, apps)) = self.0.get_mut(i) {
            apps.push(app.to_owned());
        }
        self.drop_empty();
    }

    /// Takes `app` out of its folder; a folder left empty goes away.
    pub fn take_out(&mut self, app: &str) {
        self.take_out_only(app);
        self.drop_empty();
    }

    pub fn rename(&mut self, i: usize, name: &str) {
        if let Some(folder) = self.0.get_mut(i) {
            // Tabs and line breaks would break the file.
            folder.0 = name.replace(['\t', '\n', '\r'], " ");
        }
    }

    fn take_out_only(&mut self, app: &str) {
        for (_, apps) in &mut self.0 {
            apps.retain(|a| a != app);
        }
    }

    fn drop_empty(&mut self) {
        self.0.retain(|(_, apps)| !apps.is_empty());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folders_round_trip_and_tidy_up() {
        let mut f = Folders::default();
        let games = f.create("Ordner");
        f.put("a/A", games);
        f.put("b/B", games);
        f.rename(games, "Spiele\t!");
        let tools = f.create("Ordner");
        assert_eq!(f.name(tools), "Ordner 1");
        f.put("c/C", tools);
        f.put("b/B", tools); // moves, does not copy
        assert_eq!(f.apps(games), ["a/A"]);
        assert_eq!(f.folder_of("b/B"), Some(tools));
        let again = Folders::parse(&f.to_text());
        assert_eq!(again, f);
        assert_eq!(again.name(0), "Spiele !");
        f.take_out("a/A"); // its folder is empty now and goes away
        assert_eq!(f.len(), 1);
        assert_eq!(f.name(0), "Ordner 1");
    }
}
