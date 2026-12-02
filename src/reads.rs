//! What each output read while it was built.
//!
//! The record decides what to publish and what serve rebuilds, so it must be
//! complete: everything an output can see of the site goes through a reader
//! that records the key first. A read that skipped it would leave serve
//! showing a stale page; the test that serve's output equals a full build is
//! what catches one.

use std::collections::HashMap;

use crate::ids::{
    AssetId, DataId, LanguageId, ListId, NameId, OutputId, PageId, PictureId, TemplateId,
};
use crate::source::{Place, SourceId};

/// One thing an output read.
#[derive(Copy, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
pub enum Key {
    /// A field of a page, by name: `title`, `date`, or the author's own.
    Field(PageId, NameId),
    /// What every page writes under one name in its front matter, and
    /// which pages there are to write it.
    FieldOfEvery(NameId),
    /// What each page writing the first name, or handed it, as the text
    /// named second where there is one, answers to the third, in the order
    /// of their addresses, and which pages those are.
    FieldOfWriters(NameId, Option<NameId>, NameId),
    /// A page's body as built.
    Body(PageId),
    /// The previous and next page in each of the page's lists.
    Neighbours(PageId),
    /// Which pages are the page's translations.
    Translations(PageId),
    /// Which pages link to the page from their writing, in their order.
    Backlinks(PageId),
    /// Which pages link to each page, as [`Key::Backlinks`] has it, and
    /// which pages there are.
    BacklinksOfEvery,
    /// A page's sharing card. Reading it announces the card, so it is drawn.
    Card(PageId),
    /// The members on one page of a list (counted from 1), and whether another follows.
    ListPage(ListId, u32),
    /// The newest members of a list, as its feed carries them.
    ListHead(ListId),
    /// Every member of a list, dated or not.
    Members(ListId),
    /// What a list is known by but for its members: the page that speaks
    /// for it and whether that is published, its feeds' addresses and its
    /// order.
    List(ListId),
    /// Which pages there are, where each is published and in which
    /// language, a list's later pages among them.
    Pages,
    /// Which folders a language lists, and in what order.
    Folders(LanguageId),
    /// Which list is a language's own, and the home page that lands for
    /// it.
    Home(LanguageId),
    /// Which list each spelling of a tag or a series leads to.
    Spellings,
    /// Which lists exist, and which spellings lead to each.
    Lists,
    /// Which of one language's lists exist, and which spellings lead to each.
    ListsIn(LanguageId),
    Setting(NameId),
    /// A language: its tag as `language` declares it, and its words, from
    /// the site's file in `languages/` or Statac's own.
    Language(LanguageId),
    Template(TemplateId),
    Data(DataId),
    Asset(AssetId),
    /// A picture: what its header and the file describing it say, and its
    /// copies.
    Picture(PictureId),
    /// Which picture files the site has, as a name that reached none reads.
    Pictures,
    /// A file beside the writing, by its place among them: where it is
    /// published, its size and what it holds.
    Beside(u32),
    /// A file in `static/`, by its place among them.
    Static(u32),
    /// Which files the site has beside the writing and in `static/`, as a
    /// name that reached none reads.
    Files,
    /// A file under `fetched/`, by [`crate::fetched::key`] of its path
    /// there, as a read that found none reads: whether it is there now,
    /// and what the record says of it.
    Fetched(u64),
    /// The mentions of a page kept in `fetched/mentions/`, each as its
    /// file says it.
    Mentions(PageId),
    /// The build's date. Reading it is what makes an output change from one day to the next.
    Today,
}

/// The ids of one reading of a site as a later reading of it has them. An
/// id is an index into one reading's arenas, so what an earlier reading
/// recorded is carried over by what each id named there; none where the
/// later reading has nothing of that name, or holds it changed.
#[derive(Default)]
pub(crate) struct Translation {
    /// A file read is the same file only where its text is the same, so a
    /// place in it is the same place.
    pub(crate) sources: Vec<Option<SourceId>>,
    pub(crate) pages: Vec<Option<PageId>>,
    pub(crate) lists: Vec<Option<ListId>>,
    pub(crate) names: Vec<NameId>,
    pub(crate) templates: Vec<Option<TemplateId>>,
    pub(crate) data: Vec<Option<DataId>>,
    pub(crate) assets: Vec<Option<AssetId>>,
    pub(crate) pictures: Vec<Option<PictureId>>,
    pub(crate) beside: Vec<Option<u32>>,
    pub(crate) statics: Vec<Option<u32>>,
    /// The old addresses that send readers on, and the feeds, each by its
    /// place among them.
    pub(crate) redirects: Vec<Option<usize>>,
    pub(crate) feeds: Vec<Option<usize>>,
}

fn carried<I: crate::ids::Id>(over: &[Option<I>], id: I) -> Option<I> {
    over.get(id.index()).copied().flatten()
}

impl Translation {
    pub(crate) fn page(&self, id: PageId) -> Option<PageId> {
        carried(&self.pages, id)
    }

    pub(crate) fn list(&self, id: ListId) -> Option<ListId> {
        carried(&self.lists, id)
    }

    pub(crate) fn template(&self, id: TemplateId) -> Option<TemplateId> {
        carried(&self.templates, id)
    }

    pub(crate) fn picture(&self, id: PictureId) -> Option<PictureId> {
        carried(&self.pictures, id)
    }

    pub(crate) fn place(&self, place: Place) -> Option<Place> {
        let source = self.sources.get(place.source.index() as usize)?;
        Some(Place {
            source: (*source)?,
            span: place.span,
        })
    }

    /// `key` as the later reading names it.
    pub(crate) fn key(&self, key: Key) -> Option<Key> {
        use crate::ids::Id;
        let at = |over: &[Option<u32>], at: u32| over.get(at as usize).copied().flatten();
        Some(match key {
            Key::Field(page, name) => Key::Field(self.page(page)?, *self.names.get(name.index())?),
            Key::Body(page) => Key::Body(self.page(page)?),
            Key::Neighbours(page) => Key::Neighbours(self.page(page)?),
            Key::Translations(page) => Key::Translations(self.page(page)?),
            Key::Backlinks(page) => Key::Backlinks(self.page(page)?),
            Key::Card(page) => Key::Card(self.page(page)?),
            Key::Mentions(page) => Key::Mentions(self.page(page)?),
            Key::ListPage(list, number) => Key::ListPage(self.list(list)?, number),
            Key::ListHead(list) => Key::ListHead(self.list(list)?),
            Key::Members(list) => Key::Members(self.list(list)?),
            Key::List(list) => Key::List(self.list(list)?),
            Key::FieldOfEvery(name) => Key::FieldOfEvery(*self.names.get(name.index())?),
            Key::FieldOfWriters(writing, wanted, name) => {
                let name_of = |name: NameId| self.names.get(name.index()).copied();
                let wanted = match wanted {
                    Some(wanted) => Some(name_of(wanted)?),
                    None => None,
                };
                Key::FieldOfWriters(name_of(writing)?, wanted, name_of(name)?)
            }
            Key::Setting(name) => Key::Setting(*self.names.get(name.index())?),
            Key::Template(id) => Key::Template(self.template(id)?),
            Key::Data(id) => Key::Data(carried(&self.data, id)?),
            Key::Asset(id) => Key::Asset(carried(&self.assets, id)?),
            Key::Picture(id) => Key::Picture(self.picture(id)?),
            Key::Beside(file) => Key::Beside(at(&self.beside, file)?),
            Key::Static(file) => Key::Static(at(&self.statics, file)?),
            // The languages a site declares are part of what makes a
            // later reading comparable at all.
            Key::Lists | Key::ListsIn(_) | Key::Language(_) => key,
            Key::Pages | Key::Folders(_) | Key::Home(_) | Key::Spellings => key,
            Key::BacklinksOfEvery => key,
            Key::Pictures | Key::Files | Key::Fetched(_) | Key::Today => key,
        })
    }
}

/// The reads of one output, in the order they happened.
///
/// An output that reads fields of page after page, as a loop over every
/// page does, would hold a read for each on a site of any size, and every
/// output built so would. Past [`MANY`] of them it holds one read for each
/// name instead, of that field on every page, which covers the rest. Past
/// [`MANY`] reads of pages' backlinks, likewise, it holds one of every
/// page's.
#[derive(Default, Clone, Debug)]
pub struct Reads {
    keys: Vec<Key>,
    /// How many reads of a page's field it holds.
    fields: usize,
    /// The names it holds a read of on every page for, having held
    /// [`MANY`] reads of fields.
    every: Vec<NameId>,
    /// How many reads of a page's backlinks it holds.
    backlinks: usize,
    /// Whether it holds a read of every page's backlinks, having held
    /// [`MANY`] reads of a page's.
    every_backlinks: bool,
    /// Whether it holds a read of which pages there are, which a loop
    /// over every page reads at each.
    pages: bool,
}

/// How many reads of a page's field, and of a page's backlinks, an output
/// holds one by one.
pub const MANY: usize = 1024;

impl Reads {
    /// The reads `keys`, in that order.
    pub(crate) fn of(keys: Vec<Key>) -> Reads {
        let mut reads = Reads::default();
        for key in keys {
            reads.read(key);
        }
        reads
    }

    #[inline]
    pub(crate) fn read(&mut self, key: Key) {
        // The read before it over again, as a loop asking each page the
        // same thing of the site makes.
        if self.keys.last() == Some(&key) {
            return;
        }
        if key == Key::Pages {
            if self.pages {
                return;
            }
            self.pages = true;
        }
        if let Key::Field(_, name) = key {
            if self.fields >= MANY {
                if !self.every.contains(&name) {
                    self.every.push(name);
                    self.keys.push(Key::FieldOfEvery(name));
                }
                return;
            }
            self.fields += 1;
        }
        if let Key::Backlinks(_) = key {
            if self.backlinks >= MANY {
                if !self.every_backlinks {
                    self.every_backlinks = true;
                    self.keys.push(Key::BacklinksOfEvery);
                }
                return;
            }
            self.backlinks += 1;
        }
        self.keys.push(key);
    }

    pub fn keys(&self) -> &[Key] {
        &self.keys
    }

    /// The cards this output announced.
    pub(crate) fn cards(&self) -> impl Iterator<Item = PageId> + '_ {
        self.keys.iter().filter_map(|key| match key {
            Key::Card(page) => Some(*page),
            _ => None,
        })
    }
}

/// What an output asked for by name: the names at the top of its own page
/// and of the site, and the files under `data/` it reached. Each is held
/// once, in order. Unlike its reads, this decides nothing of a build; it
/// says which names a page's templates use.
#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub(crate) struct Asked {
    page: Vec<NameId>,
    site: Vec<NameId>,
    data: Vec<DataId>,
}

impl Asked {
    pub(crate) fn ask_page(&mut self, name: NameId) {
        hold(&mut self.page, name);
    }

    pub(crate) fn ask_site(&mut self, name: NameId) {
        hold(&mut self.site, name);
    }

    pub(crate) fn reach(&mut self, file: DataId) {
        hold(&mut self.data, file);
    }

    pub(crate) fn asked_page(&self, name: NameId) -> bool {
        self.page.binary_search(&name).is_ok()
    }

    pub(crate) fn asked_site(&self, name: NameId) -> bool {
        self.site.binary_search(&name).is_ok()
    }

    pub(crate) fn reached(&self, file: DataId) -> bool {
        self.data.binary_search(&file).is_ok()
    }

    /// Holds what `other` asked too.
    pub(crate) fn extend(&mut self, other: &Asked) {
        other.page.iter().for_each(|&name| self.ask_page(name));
        other.site.iter().for_each(|&name| self.ask_site(name));
        other.data.iter().for_each(|&file| self.reach(file));
    }

    /// The same as the later reading `to` names it; none where it has
    /// nothing of a name or file asked.
    pub(crate) fn carried(&self, to: &Translation) -> Option<Asked> {
        use crate::ids::Id;
        let name = |name: &NameId| to.names.get(name.index()).copied();
        let mut asked = Asked::default();
        for name in self.page.iter().map(name) {
            asked.ask_page(name?);
        }
        for name in self.site.iter().map(name) {
            asked.ask_site(name?);
        }
        for &file in &self.data {
            asked.reach(carried(&to.data, file)?);
        }
        Some(asked)
    }
}

/// Holds `it` among `held`, once and in order.
#[inline]
fn hold<T: Ord>(held: &mut Vec<T>, it: T) {
    if let Err(at) = held.binary_search(&it) {
        held.insert(at, it);
    }
}

/// Every output's reads, and the reverse: who read a key.
#[derive(Default)]
pub(crate) struct Record {
    reads: HashMap<OutputId, Reads>,
    readers: HashMap<Key, Vec<OutputId>>,
}

impl Record {
    /// Replaces what `output` read last time.
    pub(crate) fn set(&mut self, output: OutputId, reads: Reads) {
        self.forget(output);
        let mut keys = reads.keys.clone();
        keys.sort_unstable();
        keys.dedup();
        for key in keys {
            self.readers.entry(key).or_default().push(output);
        }
        self.reads.insert(output, reads);
    }

    pub(crate) fn forget(&mut self, output: OutputId) {
        let Some(old) = self.reads.remove(&output) else {
            return;
        };
        for key in old.keys {
            if let Some(readers) = self.readers.get_mut(&key) {
                readers.retain(|&o| o != output);
                if readers.is_empty() {
                    self.readers.remove(&key);
                }
            }
        }
    }

    /// Every key some output read, each once.
    pub(crate) fn keys(&self) -> impl Iterator<Item = Key> + '_ {
        self.readers.keys().copied()
    }

    /// The outputs that read any of `changed`, each once, in id order.
    #[cfg(test)]
    pub(crate) fn affected(&self, changed: &[Key]) -> Vec<OutputId> {
        let mut outputs: Vec<OutputId> = changed
            .iter()
            .filter_map(|key| self.readers.get(key))
            .flatten()
            .copied()
            .collect();
        outputs.sort_unstable();
        outputs.dedup();
        outputs
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::{Id, Names};

    fn output(i: usize) -> OutputId {
        OutputId::from_index(i)
    }

    fn page(i: usize) -> PageId {
        PageId::from_index(i)
    }

    #[test]
    fn an_edited_body_reaches_only_what_read_it() {
        let mut names = Names::default();
        let title = names.intern("title");
        let mut record = Record::default();

        let mut post = Reads::default();
        post.read(Key::Field(page(0), title));
        post.read(Key::Body(page(0)));
        record.set(output(0), post);

        let mut list = Reads::default();
        list.read(Key::ListPage(ListId::from_index(0), 1));
        list.read(Key::Field(page(0), title));
        record.set(output(1), list);

        assert_eq!(record.affected(&[Key::Body(page(0))]), [output(0)]);
        assert_eq!(
            record.affected(&[Key::Field(page(0), title)]),
            [output(0), output(1)]
        );
    }

    #[test]
    fn a_rebuilt_output_forgets_what_it_no_longer_reads() {
        let mut record = Record::default();
        let mut before = Reads::default();
        before.read(Key::Today);
        record.set(output(0), before);
        record.set(output(0), Reads::default());
        assert!(record.affected(&[Key::Today]).is_empty());
    }

    #[test]
    fn reading_a_key_twice_affects_the_output_once() {
        let mut record = Record::default();
        let mut reads = Reads::default();
        reads.read(Key::Lists);
        reads.read(Key::Lists);
        record.set(output(3), reads);
        assert_eq!(record.affected(&[Key::Lists, Key::Lists]), [output(3)]);
    }

    #[test]
    fn many_reads_of_fields_are_held_as_one_for_each_name() {
        let mut names = Names::default();
        let (title, date) = (names.intern("title"), names.intern("date"));
        let mut reads = Reads::default();
        for i in 0..MANY {
            reads.read(Key::Field(page(i), title));
        }
        assert_eq!(reads.keys().len(), MANY);
        for i in 0..MANY {
            reads.read(Key::Field(page(MANY + i), title));
            reads.read(Key::Field(page(i), date));
            reads.read(Key::Body(page(i)));
        }
        let held = &reads.keys()[MANY..];
        assert_eq!(
            held[..3],
            [
                Key::FieldOfEvery(title),
                Key::FieldOfEvery(date),
                Key::Body(page(0))
            ]
        );
        assert_eq!(held.len(), 2 + MANY);
        // Carried to a later reading, they are held the same.
        assert_eq!(Reads::of(reads.keys().to_vec()).keys(), reads.keys());
    }

    #[test]
    fn many_reads_of_backlinks_are_held_as_one() {
        let mut reads = Reads::default();
        for i in 0..MANY {
            reads.read(Key::Backlinks(page(i)));
        }
        assert_eq!(reads.keys().len(), MANY);
        for i in 0..MANY {
            reads.read(Key::Backlinks(page(MANY + i)));
            reads.read(Key::Body(page(i)));
        }
        let held = &reads.keys()[MANY..];
        assert_eq!(held[..2], [Key::BacklinksOfEvery, Key::Body(page(0))]);
        assert_eq!(held.len(), 1 + MANY);
        // Carried to a later reading, they are held the same.
        assert_eq!(Reads::of(reads.keys().to_vec()).keys(), reads.keys());
    }

    #[test]
    fn what_is_asked_is_held_once_in_order_and_carried_by_name() {
        let mut names = Names::default();
        let (title, date) = (names.intern("title"), names.intern("date"));
        let mut asked = Asked::default();
        asked.ask_page(date);
        asked.ask_page(title);
        asked.ask_page(date);
        asked.ask_site(title);
        asked.reach(DataId::from_index(1));
        assert_eq!(asked.page, [title, date]);
        assert!(asked.asked_page(title) && asked.asked_site(title) && !asked.asked_site(date));
        assert!(asked.reached(DataId::from_index(1)) && !asked.reached(DataId::from_index(0)));

        // A later reading that numbers the names the other way about.
        let to = Translation {
            names: vec![date, title],
            data: vec![None, Some(DataId::from_index(0))],
            ..Translation::default()
        };
        let carried = asked.carried(&to).unwrap();
        assert_eq!(carried.page, [title, date]);
        assert!(carried.asked_site(date) && carried.reached(DataId::from_index(0)));
        // A file the later reading holds changed can't be carried.
        let to = Translation {
            names: vec![title, date],
            data: vec![None, None],
            ..Translation::default()
        };
        assert_eq!(asked.carried(&to), None);
    }

    #[test]
    fn cards_read_are_cards_announced() {
        let mut reads = Reads::default();
        reads.read(Key::Body(page(0)));
        reads.read(Key::Card(page(2)));
        assert_eq!(reads.cards().collect::<Vec<_>>(), [page(2)]);
    }
}
