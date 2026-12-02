//! A session rebuilding what each save touches leaves what a build of the
//! same files leaves: after every edit in a sequence, the session's folder
//! equals a fresh build's byte for byte, and the two tell the same
//! problems.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, SystemTime};

use image::{ImageFormat, Rgb, RgbImage};
use statac::build::incremental::Checking;
use statac::build::{self, Mode, Options, Outcome};
use statac::reads::Key;
use statac::report::Report;
use statac::serve::session::{Round, Session};

/// A site in a folder of its own, removed with it, and the site checked
/// again each time a session's round is held to a build.
struct Site {
    top: PathBuf,
    checking: RefCell<Checking>,
}

const TODAY: &str = "2026-10-04";

/// The home page of [`Site::listing`].
const HOME_PAGE: &str = "---\ntitle: Home\n---\nThe home page.\n";

const SETTINGS: &str = "title: Site\nlanguage: [en, de]\nurl: https://example.org\n\
                        feed_key: key\ntimezone: UTC\nposts_per_page: 2\ntags.pages: true\n\
                        feed: true\n";

const BASE: &str = "<!doctype html>\n<title>{{ headline(page) }}</title>\n{{ css('site.css') }}\n\
                    <nav>{% for tag in site.tags %}<a href=\"{{ tag.url }}\">{{ tag.name }}</a>\
                    {% endfor %}</nav>\n";

const HOME: &str = "{{ page.content }}\n\
                    {% for post in page.posts %}<a href=\"{{ post.url }}\">{{ post.title }}</a>\
                    {{ post.excerpt }}{% endfor %}\n\
                    {% if page.next %}<a href=\"{{ page.next.url }}\">Older</a>{% endif %}\n\
                    <ul>{% for person in site.data.people %}<li>{{ person.name }}</li>\
                    {% endfor %}</ul>\n";

const PAGE: &str = "{{ page.content }}\n\
                    {% for tag in page.tags %}<a href=\"{{ tag.url }}\">{{ tag.name }}</a>\
                    {% endfor %}\n\
                    {% if page.previous %}<a href=\"{{ page.previous.url }}\">\
                    {{ page.previous.title }}</a>{% endif %}\n\
                    {% if page.next %}<a href=\"{{ page.next.url }}\">{{ page.next.title }}</a>\
                    {% endif %}\n\
                    {% for other in page.translations %}<a href=\"{{ other.url }}\">\
                    {{ other.language }}</a>{% endfor %}\n";

const FEED: &str = "<feed>{% for post in posts %}<entry>{{ post.url }} {{ post.title }} \
                    {{ post.content }}</entry>{% endfor %}</feed>\n";

/// The feed of [`Site::listing`], which gives each post the id a feed
/// reader knows it by.
const LISTED_FEED: &str = "<feed><id>{{ feed_id(page) }}</id>{% for post in posts %}\
                           <entry><id>{{ feed_id(post) }}</id>{{ post.url }} {{ post.title }}\
                           </entry>{% endfor %}</feed>\n";

/// The frame of every page of [`Site::listing`]: a menu of each folder and
/// each page asking into it, and the page's translations.
const LISTED_BASE: &str = "<!doctype html>\n\
    <html lang=\"{{ page.language }}\">\n\
    <title>{{ headline(page) }} - {{ site.title }}</title>\n\
    {% if site.feed %}<link rel=\"alternate\" href=\"{{ site.feed }}\">{% endif %}\n\
    <nav><a href=\"{{ site.languages[page.language].url }}\">Home</a>\
    {% for folder in site.folders %}<a href=\"{{ folder.url }}\">{{ headline(folder.page) }}</a>\
    {% endfor %}\
    {% for entry in site.pages | selectattr(\"menu\") | selectattr(\"language\", \"eq\", page.language) %}\
    <a href=\"{{ entry.url }}\">{{ headline(entry) }}</a>{% endfor %}</nav>\n\
    {% for other in page.translations %}<a href=\"{{ other.url }}\">{{ other.language }}</a>\
    {% endfor %}\n";

/// The rest of each page of [`Site::listing`], by its template.
const LISTED: [(&str, &str); 5] = [
    (
        "home",
        "{{ page.content }}\n\
         {% for folder in site.folders if folder.posts %}<h2>{{ folder.title }}</h2>\
         {% for post in folder.posts[:5] %}<a href=\"{{ post.url }}\">{{ post.title }}</a>\
         {% endfor %}{% endfor %}\n",
    ),
    (
        "folder",
        "{{ page.content }}\n\
         {% for post in page.posts %}<a href=\"{{ post.url }}\">{{ post.title }}</a>{% endfor %}\n\
         {% if page.next %}<a href=\"{{ page.next.url }}\">Older</a>{% endif %}\n",
    ),
    (
        "page",
        "{{ page.content }}\n\
         {% for tag in page.tags %}<a href=\"{{ tag.url }}\">{{ tag.name }}</a>{% endfor %}\n",
    ),
    (
        "tags",
        "{{ page.content }}\n\
         {% for tag in site.tags %}<a href=\"{{ tag.url }}\">{{ tag }}</a>{% endfor %}\n",
    ),
    (
        "search",
        "{% set elsewhere = site.search_without_javascript %}\
         {% if elsewhere %}<form action=\"{{ elsewhere.action }}\">\
         <input name=\"{{ elsewhere.words }}\">{% for field in elsewhere.fields %}\
         <input type=\"hidden\" name=\"{{ field.name }}\" value=\"{{ field.value }}\">\
         {% endfor %}</form>{% endif %}\n\
         {% set box = page.search_box() %}<search data-index=\"{{ box.index }}\"></search>\n\
         {{ page.content }}\n",
    ),
];

const LATIN: &[u8] = include_bytes!("../src/cards/fonts/test/test-latin.ttf");

fn jpeg(width: u32, height: u32) -> Vec<u8> {
    let picture = RgbImage::from_fn(width, height, |x, y| {
        Rgb([(x * 3) as u8, (y * 5) as u8, 90])
    });
    let mut bytes = std::io::Cursor::new(Vec::new());
    picture.write_to(&mut bytes, ImageFormat::Jpeg).unwrap();
    bytes.into_inner()
}

/// A picture of one grey, `width` by `height`.
fn png(width: u32, height: u32, grey: u8) -> Vec<u8> {
    let picture = RgbImage::from_pixel(width, height, Rgb([grey, grey, grey]));
    let mut bytes = std::io::Cursor::new(Vec::new());
    picture.write_to(&mut bytes, ImageFormat::Png).unwrap();
    bytes.into_inner()
}

fn post(title: &str, date: &str, tags: &str, text: &str) -> String {
    format!("---\ntitle: {title}\ndate: {date}\ntags: [{tags}]\n---\n{text}\n")
}

/// A post in the folder of posts of [`Site::listing`].
fn listed_post(n: u32, tags: &str) -> String {
    let text = format!("Post {n} says this.");
    post(&format!("Post {n}"), &format!("2026-01-0{n}"), tags, &text)
}

impl Site {
    fn empty(name: &str) -> Site {
        let top = std::env::temp_dir().join(format!("statac-serve-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&top);
        Site {
            top,
            checking: RefCell::new(Checking::new()),
        }
    }

    /// A site in two languages with paged lists, tags, a feed, a snippet, a
    /// data file, a stylesheet, an old address and a photograph.
    fn new(name: &str) -> Site {
        let site = Site::empty(name);
        site.write("statac.yaml", SETTINGS);
        site.write("templates/home.html", &format!("{BASE}{HOME}"));
        site.write("templates/folder.html", &format!("{BASE}{HOME}"));
        site.write("templates/page.html", &format!("{BASE}{PAGE}"));
        site.write("templates/feed.xml", FEED);
        site.write(
            "templates/redirect.html",
            "<a href=\"{{ to }}\">{{ title }}</a>\n",
        );
        site.write("snippets/aside.html", "<aside>{{ text }}</aside>\n");
        site.write("assets/site.css", "body { margin: 0; }\n");
        site.write("data/people.yaml", "- name: Person 1\n- name: Person 2\n");
        site.write(
            "content/index.md",
            "---\ntitle: Home\n---\nThe home page.\n",
        );
        site.write(
            "content/de/index.md",
            "---\ntitle: Start\n---\nDie Startseite.\n",
        );
        for n in 1..=5 {
            let text = format!("Post {n} says this.\n\nAnd [the first](/post-1/).");
            let date = format!("2026-01-0{n}");
            site.write(
                &format!("content/post-{n}.md"),
                &post(&format!("Post {n}"), &date, "one", &text),
            );
        }
        site.write(
            "content/de/post-1.md",
            &post("Beitrag 1", "2026-01-01", "eins", "Der erste Beitrag."),
        );
        site.write(
            "content/post-6/index.md",
            "---\ntitle: Post 6\ndate: 2026-01-06\nredirect_from: /old-6/\n---\n\
             A photograph.\n\n![](photo-1.jpg)\n\n@aside(text='Beside the writing.')\n",
        );
        site.put("content/post-6/photo-1.jpg", &jpeg(48, 32));
        site
    }

    /// A site in English and German with an address, a folder of posts
    /// and one of notes, a page listing every tag, a page that searches in
    /// each language and a menu, with eight posts, tagged `one` and some
    /// `two`, three to a page.
    fn listing(name: &str) -> Site {
        let site = Site::empty(name);
        site.write(
            "statac.yaml",
            "title: Site\nurl: https://example.org\nlanguage: [en, de]\ntimezone: UTC\n\
             feed_key: key\ntags.pages: true\nseries.pages: true\nposts_per_page: 3\n\
             feed: true\n",
        );
        for (template, rest) in LISTED {
            site.write(
                &format!("templates/{template}.html"),
                &format!("{LISTED_BASE}{rest}"),
            );
        }
        site.write("templates/feed.xml", LISTED_FEED);
        site.write("content/index.md", HOME_PAGE);
        site.write(
            "content/de/index.md",
            "---\ntitle: Start\n---\nDie Startseite.\n",
        );
        site.write("content/posts/index.md", "---\ntitle: Posts\n---\n");
        site.write("content/notes/index.md", "---\ntitle: Notes\n---\n");
        site.write(
            "content/notes/note-1.md",
            "---\ntitle: Note 1\ndate: 2026-01-01\n---\nA note.\n",
        );
        let tags = "---\ntitle: Tags\nlayout: tags\nsearch: false\n---\n";
        let search = "---\ntitle: Search\nmenu: true\nsearch: false\nlayout: search\n---\n";
        for language in ["", "de/"] {
            site.write(&format!("content/{language}tags.md"), tags);
            site.write(&format!("content/{language}search.md"), search);
        }
        for n in 1..=8 {
            let tags = if n % 3 == 0 { "one, two" } else { "one" };
            site.write(&format!("content/posts/post-{n}.md"), &listed_post(n, tags));
        }
        site
    }

    fn root(&self) -> PathBuf {
        self.top.join("site")
    }

    fn write(&self, path: &str, text: &str) {
        self.put(path, text.as_bytes());
    }

    fn put(&self, path: &str, bytes: &[u8]) {
        let path = self.root().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }

    fn read(&self, path: &str) -> String {
        fs::read_to_string(self.root().join(path)).unwrap()
    }

    fn remove(&self, path: &str) {
        fs::remove_file(self.root().join(path)).unwrap();
    }

    fn options(&self) -> Options {
        Options {
            mode: Mode::Build,
            site: self.root(),
            out: Some(self.top.join("fresh")),
            today: statac::date::read(TODAY).ok(),
            drafts: false,
            url: None,
        }
    }

    /// What a build of the site as it stands leaves, and says.
    fn fresh(&self, options: &Options) -> (Vec<(String, Vec<u8>)>, String) {
        let outcome = build::run(options);
        (files(&options.out()), self.said(&outcome))
    }

    /// Every problem drawn in full but an address gone, the JavaScript
    /// carried and what was published. A round adds to `published.txt`
    /// after reading it, so a build after the round reads another file
    /// than the round did, and is told of it otherwise.
    fn said(&self, outcome: &Outcome) -> String {
        let root = self.root();
        let report = Report::new(outcome.sources(), &root, false);
        let problems: Vec<_> = (outcome.problems.iter())
            .filter(|problem| problem.kind.code().name() != "url-gone")
            .cloned()
            .collect();
        format!(
            "{}{}{:?}",
            report.check(&problems, &outcome.quiet),
            report.javascript(&outcome.javascript),
            outcome.published,
        )
    }

    /// Holds what `round` left in the session's folder, and said, to a
    /// fresh build of the same files.
    fn same(&self, session: &Session, round: &Round, after: &str) {
        self.same_as(&self.options(), session, round, after);
    }

    /// [`Site::same`], the build being asked as `options` has it. The site
    /// checked again is held to a fresh check asked the same.
    fn same_as(&self, options: &Options, session: &Session, round: &Round, after: &str) {
        let (fresh, said) = self.fresh(options);
        assert_eq!(self.said(&round.outcome), said, "after {after}");
        let options = &Options {
            mode: Mode::Check,
            out: None,
            ..options.clone()
        };
        let checked = self.checking.borrow_mut().check(options);
        let fresh_check = build::run(options);
        let checked = self.said(&checked);
        assert_eq!(checked, self.said(&fresh_check), "checked after {after}");
        let held = files(session.folder());
        let names = |files: &[(String, Vec<u8>)]| -> Vec<String> {
            files.iter().map(|(name, _)| name.clone()).collect()
        };
        assert_eq!(names(&held), names(&fresh), "after {after}");
        for ((name, held), (_, fresh)) in held.iter().zip(&fresh) {
            let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
            assert!(
                held == fresh,
                "{name} after {after}:\n{}\n{}",
                text(held),
                text(fresh)
            );
        }
        // A round that stops writes nothing, so what it built again is held
        // to nothing here.
        if !round.outcome.stopped() {
            REACHED.with_borrow_mut(|reached| reached.extend(round.changed.iter().map(kind)));
        }
    }
}

impl Drop for Site {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.top);
    }
}

/// Every file under `folder`, by its path with forward slashes, with its
/// bytes.
fn files(folder: &Path) -> Vec<(String, Vec<u8>)> {
    let mut found = Vec::new();
    let mut folders = vec![folder.to_path_buf()];
    while let Some(next) = folders.pop() {
        for entry in fs::read_dir(&next).into_iter().flatten() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                folders.push(path);
            } else {
                let rel = path.strip_prefix(folder).unwrap();
                let rel = rel.to_string_lossy().replace('\\', "/");
                found.push((rel, fs::read(&path).unwrap()));
            }
        }
    }
    found.sort();
    found
}

/// An edit to a site, and what it is called where a test fails after it.
type Edit<'a> = (&'a str, &'a dyn Fn(&Site));

/// Starts a session on `site`, holds it to a build, and then holds it to
/// one again after each of `edits`, made in turn. Gives how many outputs
/// each round built, of how many.
fn through(site: &Site, edits: &[Edit]) -> Vec<(usize, usize)> {
    let (mut session, round) = Session::start(&Options {
        out: None,
        ..site.options()
    });
    session.note_changes();
    assert!(!round.outcome.stopped(), "{}", site.said(&round.outcome));
    site.same(&session, &round, "the first build");
    let mut built = vec![(round.built, round.outputs)];
    let mut stopped = false;
    for (after, edit) in edits {
        edit(site);
        let round = session.rebuild();
        site.same(&session, &round, after);
        // A session builds on the last round that wrote the site, and a
        // check on the last check, whether or not it stopped.
        if !stopped {
            let checked = site.checking.borrow().built();
            assert_eq!(
                checked,
                (round.built, round.outputs),
                "checked after {after}"
            );
        }
        stopped = round.outcome.stopped();
        built.push((round.built, round.outputs));
    }
    built
}

/// Every kind of key an output can read, by name, and the kind of a key.
/// A kind added to `Key` fails to compile in `kind` until it is named here,
/// and then fails the census until an edit reaches it or it is told
/// unreachable.
macro_rules! kinds {
    ($($kind:ident),* $(,)?) => {
        const KINDS: &[&str] = &[$(stringify!($kind)),*];

        fn kind(key: &Key) -> &'static str {
            match key {
                $(Key::$kind { .. } => stringify!($kind),)*
            }
        }
    };
}

kinds![
    Field,
    FieldOfEvery,
    FieldOfWriters,
    Body,
    Neighbours,
    Translations,
    Backlinks,
    BacklinksOfEvery,
    Card,
    ListPage,
    ListHead,
    Members,
    List,
    Pages,
    Folders,
    Home,
    Spellings,
    Lists,
    ListsIn,
    Setting,
    Language,
    Template,
    Data,
    Asset,
    Picture,
    Pictures,
    Beside,
    Static,
    Files,
    Fetched,
    Mentions,
    Today,
];

type Reached = BTreeSet<&'static str>;

thread_local! {
    /// The kinds of key the edits made on this thread changed under an
    /// output that had read one, each edit followed by a round that left
    /// what a build leaves.
    static REACHED: RefCell<Reached> = RefCell::default();
}

/// Where a test the census counts has got to.
enum Run {
    Running,
    Done(Reached),
    Failed,
}

/// Each test the census counts, by the test, once it has begun.
static RUNS: Mutex<BTreeMap<usize, Run>> = Mutex::new(BTreeMap::new());
static ENDED: Condvar = Condvar::new();

/// A test being counted, which holds what it reached once it ends.
struct Counted(usize);

/// Counts `test` as it runs, unless it has run already: the test and the
/// census each run it, and the first to begin runs it while the other
/// waits.
fn counted(test: fn()) -> Option<Counted> {
    let key = test as usize;
    let mut runs = RUNS.lock().unwrap();
    loop {
        match runs.get(&key) {
            None | Some(Run::Failed) => break,
            Some(Run::Running) => runs = ENDED.wait(runs).unwrap(),
            Some(Run::Done(_)) => return None,
        }
    }
    runs.insert(key, Run::Running);
    REACHED.take();
    Some(Counted(key))
}

impl Drop for Counted {
    fn drop(&mut self) {
        let run = match std::thread::panicking() {
            true => Run::Failed,
            false => Run::Done(REACHED.take()),
        };
        RUNS.lock().unwrap().insert(self.0, run);
        ENDED.notify_all();
    }
}

/// The kinds of key the edits of `test` reached.
fn reached_by(test: fn()) -> Reached {
    test();
    match &RUNS.lock().unwrap()[&(test as usize)] {
        Run::Done(reached) => reached.clone(),
        _ => unreachable!("a test that returned is done"),
    }
}

/// The kinds of key no edit can reach.
const UNREACHABLE: &[&str] = &[
    // Read only where a name reaches no file, which stops the round, and a
    // session keeps no round that stopped for an edit to reach. A check
    // keeps one: `a_file_a_page_shows_removed_and_put_back`.
    "Files",
];

/// The tests whose edits, between them, reach every other kind of key.
const CENSUS: &[fn()] = &[
    a_sharing_card_and_what_it_is_drawn_from,
    the_photographs_a_page_lists_follow_one_added_and_removed,
    files_beside_a_page_and_in_static_added_changed_and_removed,
    the_sites_own_words_for_a_language_added_edited_and_removed,
    a_data_file_a_picture_and_what_describes_it,
    a_template_a_snippet_and_a_stylesheet,
    the_settings_and_a_translation,
    a_new_day_builds_what_read_the_day,
    a_still_fetched_and_a_still_found_absent,
    a_mention_written_changed_and_removed_rebuilds_only_the_pages_that_read_theirs,
    a_tag_or_a_series_found_by_a_spelling_follows_the_spellings_there_are,
    what_a_template_shows_of_a_folder_a_feed_and_a_home_follows_them,
    pages_chosen_from_every_page_by_a_field_follow_the_field,
    posts_and_their_tags_listed,
    backlinks_follow_links_added_removed_and_their_pages_moved,
    every_pages_backlinks_follow_links_added_removed_and_their_pages_moved,
];

/// A kind of key no edit reaches is one a read serve misses could hide in.
#[test]
fn every_kind_of_key_an_edit_can_reach_is_reached() {
    let reached: Vec<Reached> = std::thread::scope(|scope| {
        let tests = CENSUS
            .iter()
            .map(|&test| scope.spawn(move || reached_by(test)));
        let tests: Vec<_> = tests.collect();
        tests.into_iter().map(|test| test.join().unwrap()).collect()
    });
    let reached: Reached = reached.into_iter().flatten().collect();
    let unreached: Vec<&str> = (KINDS.iter().copied())
        .filter(|kind| !reached.contains(kind))
        .collect();
    assert_eq!(unreached, UNREACHABLE, "the kinds no edit reaches");
}

#[test]
fn the_first_round_is_a_whole_build_and_one_with_no_edit_builds_nothing() {
    let site = Site::new("nothing");
    let built = through(&site, &[("no edit", &|_| {})]);
    assert_eq!(built[0].0, built[0].1);
    assert_eq!(built[1].0, 0, "{built:?}");
}

#[test]
fn code_colours_turned_on_and_off_and_code_css_asked_for_rebuild_as_a_build_does() {
    let site = Site::new("colours");
    let (mut session, round) = Session::start(&Options {
        out: None,
        ..site.options()
    });
    site.same(&session, &round, "the first build");
    let text = "Post 2 says this.\n\n```rust\nfn main() {}\n```\n\n```cosole\n$ ls\n```";
    let coloured = format!("{SETTINGS}code_colours: true\n");
    let asking = format!("{BASE}{{{{ css('code.css') }}}}\n{PAGE}");
    let edits: [(&str, &str, &str); 6] = [
        (
            "a block of code",
            "content/post-2.md",
            &post("Post 2", "2026-01-02", "one", text),
        ),
        ("colours asked for", "statac.yaml", &coloured),
        (
            "a layout asking for code.css",
            "templates/page.html",
            &asking,
        ),
        (
            "the site's own code.css",
            "assets/code.css",
            ".hl-keyword { font-weight: bold; }\n",
        ),
        ("colours no longer asked for", "statac.yaml", SETTINGS),
        (
            "the layout as it was",
            "templates/page.html",
            &format!("{BASE}{PAGE}"),
        ),
    ];
    for (after, path, text) in edits {
        site.write(path, text);
        let round = session.rebuild();
        site.same(&session, &round, after);
    }
}

#[test]
fn a_body_and_a_title_reach_only_what_shows_them() {
    let site = Site::new("writing");
    let edited = post("Post 2", "2026-01-02", "one", "Post 2 says something else.");
    let retitled = post(
        "Post 2 again",
        "2026-01-02",
        "one",
        "Post 2 says something else.",
    );
    let built = through(
        &site,
        &[
            ("a body", &|site| site.write("content/post-2.md", &edited)),
            ("a title", &|site| {
                site.write("content/post-2.md", &retitled)
            }),
        ],
    );
    let outputs = built[0].1;
    assert!(built[1].0 > 0 && built[1].0 < outputs, "{built:?}");
    assert!(built[2].0 > 0 && built[2].0 < outputs, "{built:?}");
}

#[test]
fn backlinks_follow_links_added_removed_and_their_pages_moved() {
    let Some(_counted) = counted(backlinks_follow_links_added_removed_and_their_pages_moved) else {
        return;
    };
    let site = Site::new("backlinks");
    site.write(
        "templates/page.html",
        &format!(
            "{BASE}{PAGE}<ul>{{% for other in page.backlinks %}}<li><a href=\"{{{{ other.url }}}}\">\
             {{{{ other.title }}}}</a></li>{{% endfor %}}</ul>\n"
        ),
    );
    let linking = |title: &str, text: &str| post(title, "2026-01-03", "one", text);
    let built = through(
        &site,
        &[
            ("a link added", &|site| {
                site.write(
                    "content/post-3.md",
                    &linking("Post 3", "Post 3 says this.\n\nAnd [the second](/post-2/)."),
                )
            }),
            ("its words changed", &|site| {
                site.write(
                    "content/post-3.md",
                    &linking("Post 3", "Post 3 says this.\n\nAnd [post 2](/post-2/)."),
                )
            }),
            ("the writing round it changed", &|site| {
                site.write(
                    "content/post-3.md",
                    &linking("Post 3", "Post 3 says more.\n\nAnd [post 2](/post-2/)."),
                )
            }),
            ("the linking page retitled", &|site| {
                site.write(
                    "content/post-3.md",
                    &linking("Post three", "Post 3 says more.\n\nAnd [post 2](/post-2/)."),
                )
            }),
            ("a link to an old address", &|site| {
                site.write(
                    "content/post-4.md",
                    &post(
                        "Post 4",
                        "2026-01-04",
                        "one",
                        "Post 4 says this.\n\n<a href=\"/old-6/\">6</a>",
                    ),
                )
            }),
            ("the link removed", &|site| {
                site.write(
                    "content/post-3.md",
                    &linking("Post three", "Post 3 says more."),
                )
            }),
            ("the linked page moved", &|site| {
                let text = site.read("content/post-2.md");
                site.remove("content/post-2.md");
                site.write("content/post-two.md", &text);
            }),
        ],
    );
    // A link's words and the writing round it are no page's backlinks.
    assert_eq!((built[2].0, built[3].0), (4, 4), "{built:?}");
}

#[test]
fn every_pages_backlinks_follow_links_added_removed_and_their_pages_moved() {
    let Some(_counted) =
        counted(every_pages_backlinks_follow_links_added_removed_and_their_pages_moved)
    else {
        return;
    };
    // More pages than an output holds reads of backlinks one by one, so
    // the home page, which reads every page's, holds one read of them all.
    let site = Site::empty("backlinks-of-every");
    site.write("statac.yaml", "title: Site\nurl: https://example.org\n");
    site.write(
        "templates/home.html",
        "{% for other in site.pages %}{{ other.url }}:{% for linking in other.backlinks %} \
         {{ linking.url }}{% endfor %}\n{% endfor %}",
    );
    site.write("content/index.md", HOME_PAGE);
    let pages = statac::reads::MANY + 10;
    for n in 0..pages {
        site.write(&format!("content/page-{n}.md"), &format!("Page {n}.\n"));
    }
    let every = (0..pages).map(|n| format!("[{n}](/page-{n}/)"));
    let every = every.collect::<Vec<_>>().join(" ");
    let built = through(
        &site,
        &[
            // Of the pages in the order of their addresses, the last.
            ("a link to the page read last", &|site| {
                site.write("content/page-1.md", "Page 1, [999](/page-999/).\n")
            }),
            ("a page linking to every page", &|site| {
                site.write("content/page-0.md", &format!("Page 0.\n\n{every}\n"))
            }),
            ("a linked page moved", &|site| {
                site.remove(&format!("content/page-{}.md", pages - 1));
                site.write("content/page-last.md", "Page last.\n");
            }),
            ("the links removed", &|site| {
                site.write("content/page-0.md", "Page 0.\n")
            }),
        ],
    );
    // The page linking and the home page, which reads the page linked to
    // only as one of every page.
    assert_eq!(built[1].0, 2, "{built:?}");
}

#[test]
fn a_tag_added_and_removed() {
    let site = Site::new("tag");
    let tagged = post("Post 3", "2026-01-03", "one, two", "Post 3 says this.");
    let untagged = post("Post 3", "2026-01-03", "one", "Post 3 says this.");
    through(
        &site,
        &[
            ("a tag added", &|site| {
                site.write("content/post-3.md", &tagged)
            }),
            ("a tag removed", &|site| {
                site.write("content/post-3.md", &untagged)
            }),
        ],
    );
}

#[test]
fn a_posts_date_moved_into_another_year_and_back() {
    let site = Site::new("year");
    site.write("statac.yaml", &format!("{SETTINGS}years.pages: true\n"));
    site.write(
        "templates/folder.html",
        &format!(
            "{BASE}{HOME}{{% set year = page.list %}}\
             {{% if year.previous %}}<a href=\"{{{{ year.previous.url }}}}\">\
             {{{{ year.previous }}}}</a>{{% endif %}}\
             {{% if year.next %}}<a href=\"{{{{ year.next.url }}}}\">{{{{ year.next }}}}</a>\
             {{% endif %}}\n\
             {{% for other in site.years %}}{{{{ other }}}} {{% endfor %}}\n"
        ),
    );
    let moved = |date: &str| post("Post 3", date, "one", "Post 3 says this.");
    through(
        &site,
        &[
            ("a post moved into a year of its own", &|site| {
                site.write("content/post-3.md", &moved("2025-06-01"))
            }),
            ("a post moved into another year of its own", &|site| {
                site.write("content/post-3.md", &moved("2024-06-01"))
            }),
            ("a post moved back", &|site| {
                assert!(site.top.join("fresh/2024/index.html").exists());
                site.write("content/post-3.md", &moved("2026-01-03"))
            }),
        ],
    );
    let fresh = |path: &str| site.top.join("fresh").join(path);
    assert!(fresh("2026/index.html").exists());
    assert!(!fresh("2024").exists());
}

#[test]
fn a_post_added_and_deleted() {
    let site = Site::new("post");
    // Named to be read before the posts there are, so every file read
    // after it is numbered anew.
    let early = post("Post 0", "2026-01-07", "one", "Post 0 says this.");
    through(
        &site,
        &[
            ("a post added", &|site| {
                site.write("content/a-post.md", &early)
            }),
            ("a post deleted", &|site| site.remove("content/a-post.md")),
            ("an older post deleted", &|site| {
                site.remove("content/post-2.md")
            }),
        ],
    );
}

#[test]
fn the_search_index_follows_the_writing_and_the_boxes_asking_for_it() {
    let site = Site::new("search");
    let asking = "---\ntitle: Search\n---\n@find()\n";
    site.write(
        "snippets/find.html",
        "{% set box = page.search_box() %}\
         <search id=\"{{ box.id }}\" data-index=\"{{ box.index }}\"></search>\n",
    );
    site.write("content/search.md", asking);
    let edited = post("Post 2", "2026-01-02", "one", "Post 2 says something new.");
    let added = post("Post 7", "2026-01-07", "one", "Post 7 says this.");
    through(
        &site,
        &[
            ("a post's writing edited", &|site| {
                site.write("content/post-2.md", &edited)
            }),
            ("a post added", &|site| {
                site.write("content/post-7.md", &added)
            }),
            ("the box taken out", &|site| {
                site.write("content/search.md", "---\ntitle: Search\n---\nNone.\n")
            }),
            ("the box put back", &|site| {
                site.write("content/search.md", asking)
            }),
            ("a box on a German page", &|site| {
                site.write("content/de/suche.md", "---\ntitle: Suche\n---\n@find()\n")
            }),
            ("a German page's writing edited", &|site| {
                site.write(
                    "content/de/index.md",
                    "---\ntitle: Start\n---\nDie neue Startseite.\n",
                )
            }),
            ("the English box taken out", &|site| {
                site.write("content/search.md", "---\ntitle: Search\n---\nNone.\n")
            }),
            ("the German box taken out", &|site| {
                site.write("content/de/suche.md", "---\ntitle: Suche\n---\nKeine.\n")
            }),
        ],
    );
}

/// The files of the search index `session` holds, by path.
fn search_index(session: &Session) -> Vec<(String, Vec<u8>)> {
    let files = files(session.folder()).into_iter();
    files.filter(|(name, _)| name.contains("search/")).collect()
}

#[test]
fn the_search_page_follows_the_engine_it_sends_a_search_to_without_javascript() {
    let site = Site::listing("search-elsewhere");
    let changed = |site: &Site, from: &str, to: &str| {
        let settings = site.read("statac.yaml");
        let changed = settings.replace(from, to);
        assert_ne!(changed, settings);
        site.write("statac.yaml", &changed)
    };
    through(
        &site,
        &[
            ("the engine named", &|site| {
                let settings = site.read("statac.yaml");
                site.write(
                    "statac.yaml",
                    &format!("{settings}search_without_javascript: duckduckgo\n"),
                )
            }),
            ("the site moved under a path", &|site| {
                changed(site, "https://example.org", "https://example.org/blog")
            }),
            ("the engine no longer named", &|site| {
                changed(site, "search_without_javascript: duckduckgo\n", "")
            }),
        ],
    );
}

#[test]
fn the_search_index_follows_everything_a_page_is_searched_by() {
    let site = Site::listing("search-kept");
    site.write("snippets/aside.html", "<aside>{{ text }}</aside>\n");
    let post_2 = |front: &str, text: &str| {
        format!("---\ntitle: Post 2\ndate: 2026-01-02\ntags: [one]\n{front}---\n{text}\n")
    };
    let left_out = "---\ntitle: Left out\ndate: 2026-01-05\nsearch: false\ntags: [two_words]\n---\n\
                    Not searched.\n";
    let edits: &[Edit] = &[
        ("a post's writing", &|site| {
            site.write("content/posts/post-2.md", &post_2("", "Post 2 says more."))
        }),
        ("a post's title", &|site| {
            let text = post_2("", "Post 2 says more.").replace("Post 2\n", "Post 2 again\n");
            site.write("content/posts/post-2.md", &text)
        }),
        ("a post's summary", &|site| {
            let text = post_2("summary: Said in short.\n", "Post 2 says more.");
            site.write("content/posts/post-2.md", &text)
        }),
        ("a post's date", &|site| {
            let text = post_2("", "Post 2 says more.").replace("2026-01-02", "2026-01-09");
            site.write("content/posts/post-2.md", &text)
        }),
        ("a snippet called in a post's writing", &|site| {
            let text = post_2("", "Post 2 says more.\n\n@aside(text='Beside it.')");
            site.write("content/posts/post-2.md", &text)
        }),
        ("the snippet edited", &|site| {
            site.write(
                "snippets/aside.html",
                "<aside>{{ text }} And more.</aside>\n",
            )
        }),
        // Searched by its writing all the same.
        (
            "a page whose layout leaves out its writing, calling the snippet",
            &|site| {
                site.write("templates/plain.html", "<title>{{ page.title }}</title>\n");
                site.write(
                    "content/plain.md",
                    "---\ntitle: Plain\nlayout: plain\n---\nPlain.\n\n@aside(text='Beside it.')\n",
                )
            },
        ),
        ("the snippet edited again", &|site| {
            site.write(
                "snippets/aside.html",
                "<aside>{{ text }} And still more.</aside>\n",
            )
        }),
        ("a tag one post spells", &|site| {
            site.write("content/posts/post-1.md", &listed_post(1, "one, Two Words"))
        }),
        // Pages that aren't searched, so only the spelling the tag is shown
        // with on the post can change the index.
        (
            "pages left out of search spelling the tag as most do",
            &|site| {
                site.write("content/posts/left-out-1.md", left_out);
                site.write("content/posts/left-out-2.md", left_out)
            },
        ),
        ("the pages left out removed", &|site| {
            site.remove("content/posts/left-out-1.md");
            site.remove("content/posts/left-out-2.md")
        }),
        ("a post removed", &|site| {
            site.remove("content/posts/post-3.md")
        }),
        ("the site moved under a path", &|site| {
            let settings = site.read("statac.yaml");
            let moved = settings.replace("https://example.org", "https://example.org/blog");
            assert_ne!(moved, settings);
            site.write("statac.yaml", &moved)
        }),
    ];
    let (mut session, round) = Session::start(&Options {
        out: None,
        ..site.options()
    });
    assert!(!round.outcome.stopped(), "{}", site.said(&round.outcome));
    site.same(&session, &round, "the first build");
    let mut index = search_index(&session);
    assert!(!index.is_empty());
    for (after, edit) in edits {
        edit(&site);
        let round = session.rebuild();
        site.same(&session, &round, after);
        let now = search_index(&session);
        assert!(now != index, "the index after {after} is as it was");
        index = now;
    }
}

/// Writes `text` at `path` in `site`, giving the file `modified` as the
/// time its bytes last changed.
fn written_at(site: &Site, path: &str, text: &str, modified: SystemTime) {
    site.write(path, text);
    let file = fs::File::options().write(true).open(site.root().join(path));
    file.unwrap().set_modified(modified).unwrap();
}

/// Post 2 saying `says`, which is as long as every other saying of four
/// letters.
fn post_2(says: &str) -> String {
    let text = format!("Post 2 says {says}.");
    post("Post 2", "2026-01-02", "one", &text)
}

#[test]
fn a_page_written_again_at_its_length_and_time_is_read_again() {
    let site = Site::new("same-stamp");
    let hour = Duration::from_secs(3600);
    let (earlier, later) = (SystemTime::now() - hour, SystemTime::now() + hour);
    let at = "content/post-2.md";
    through(
        &site,
        &[
            ("a page given an earlier time", &|site| {
                written_at(site, at, &post_2("this"), earlier)
            }),
            // Read again once its time is surely before the clock's, so
            // its text is kept.
            ("no edit", &|_| {}),
            // Its time set back is no time a write gave it: what tells is
            // the time anything of the file last changed, which no program
            // sets.
            ("written again at its length and given its time", &|site| {
                written_at(site, at, &post_2("that"), earlier)
            }),
            ("no edit", &|_| {}),
            ("another of its length and time put there", &|site| {
                let aside = site.top.join("post-2.md");
                fs::write(&aside, post_2("what")).unwrap();
                let file = fs::File::options().write(true).open(&aside).unwrap();
                file.set_modified(earlier).unwrap();
                fs::rename(&aside, site.root().join(at)).unwrap();
            }),
            ("no edit", &|_| {}),
            // A time the round's clock is before, as a file written within
            // the step a disk's times were in as the round began has.
            ("a page given a later time", &|site| {
                written_at(site, at, &post_2("then"), later)
            }),
            ("no edit", &|_| {}),
            ("written again within the step", &|site| {
                written_at(site, at, &post_2("when"), later)
            }),
        ],
    );
}

#[test]
fn a_file_a_page_shows_written_again_at_its_length_within_the_step_is_read_again() {
    let site = Site::new("file-same-step");
    site.write(
        "templates/note.html",
        "{{ page.file('note.txt').text }}\n{{ page.file('/note.txt').text }}\n",
    );
    site.write(
        "content/notes/index.md",
        "---\ntitle: Notes\ntype: note\n---\nNotes.\n",
    );
    site.write("content/notes/note.txt", "one\n");
    site.write("static/note.txt", "one\n");
    // A time the round's clock is before, as a file written within the
    // step a disk's times were in as the round began has.
    let later = SystemTime::now() + Duration::from_secs(3600);
    through(
        &site,
        &[
            ("a file beside a page given a later time", &|site| {
                written_at(site, "content/notes/note.txt", "two\n", later)
            }),
            ("a file in static/ given a later time", &|site| {
                written_at(site, "static/note.txt", "two\n", later)
            }),
            ("no edit", &|_| {}),
            ("the file beside written again within the step", &|site| {
                written_at(site, "content/notes/note.txt", "six\n", later)
            }),
            (
                "the file in static/ written again within the step",
                &|site| written_at(site, "static/note.txt", "six\n", later),
            ),
        ],
    );
}

#[test]
fn a_file_a_page_shows_written_within_the_step_is_known_by_its_bytes() {
    let site = Site::new("file-known-by-bytes");
    site.write(
        "templates/note.html",
        "{{ page.file('note.txt').text }}\n{{ page.file('/note.txt').text }}\n",
    );
    site.write(
        "content/notes/index.md",
        "---\ntitle: Notes\ntype: note\n---\nNotes.\n",
    );
    // A time the round's clock is before, as a file written within the
    // step a disk's times were in as the round began has.
    let later = SystemTime::now() + Duration::from_secs(3600);
    written_at(&site, "content/notes/note.txt", "one\n", later);
    site.write("static/note.txt", "one\n");
    let built = through(
        &site,
        &[
            ("no edit", &|_| {}),
            ("a file in static/ given a later time", &|site| {
                written_at(site, "static/note.txt", "two\n", later)
            }),
            ("no edit", &|_| {}),
            ("the file beside written again", &|site| {
                written_at(site, "content/notes/note.txt", "two\n", later)
            }),
            ("no edit", &|_| {}),
        ],
    );
    assert_eq!(built[1].0, 0, "{built:?}");
    assert!(built[2].0 > 0, "{built:?}");
    assert_eq!(built[3].0, 0, "{built:?}");
    assert!(built[4].0 > 0, "{built:?}");
    assert_eq!(built[5].0, 0, "{built:?}");
}

#[test]
fn files_beside_a_page_and_in_static_added_changed_and_removed() {
    let Some(_counted) = counted(files_beside_a_page_and_in_static_added_changed_and_removed)
    else {
        return;
    };
    let site = Site::new("files");
    site.write(
        "templates/note.html",
        "{{ page.file('note.txt').text }}\n{{ page.file('/note.txt').text }}\n",
    );
    site.write(
        "content/notes/index.md",
        "---\ntitle: Notes\ntype: note\n---\nNotes.\n",
    );
    site.write("content/notes/note.txt", "one\n");
    site.write("static/note.txt", "one\n");
    through(
        &site,
        &[
            ("a file in static/ added", &|site| {
                site.write("static/other.txt", "other\n")
            }),
            ("the file in static/ a page shows changed", &|site| {
                site.write("static/note.txt", "three\n")
            }),
            ("a file in static/ removed", &|site| {
                site.remove("static/other.txt")
            }),
            ("a file beside the page added", &|site| {
                site.write("content/notes/other.txt", "other\n")
            }),
            ("the file beside the page it shows changed", &|site| {
                site.write("content/notes/note.txt", "three\n")
            }),
            ("a file beside the page removed", &|site| {
                site.remove("content/notes/other.txt")
            }),
            // A name from the top reaches `content/` before `static/`.
            (
                "a file beside the writing at the name in static/",
                &|site| site.write("content/note.txt", "four\n"),
            ),
            ("and removed", &|site| site.remove("content/note.txt")),
        ],
    );
}

/// A picture beside the writing is known by its file, not by where that
/// file falls among the others.
#[test]
fn a_plain_file_added_beside_a_picture_builds_nothing() {
    let site = Site::new("plain-beside");
    let built = through(
        &site,
        &[
            ("a plain file added", &|site| {
                site.write("content/post-6/notes.txt", "Notes.\n")
            }),
            ("the plain file removed", &|site| {
                site.remove("content/post-6/notes.txt")
            }),
        ],
    );
    assert_eq!((built[1].0, built[2].0), (0, 0), "{built:?}");
}

/// A post moved with its photograph builds what shows the post or links
/// its files, not every output, though the photograph's original, which a
/// link publishes, moves with it, and not a page showing another
/// photograph. No page lists the tags, which every page moved changes.
#[test]
fn a_post_moved_with_its_photograph() {
    let site = Site::new("moved-photograph");
    let base = "<!doctype html>\n<title>{{ headline(page) }}</title>\n";
    site.write("templates/home.html", &format!("{base}{HOME}"));
    site.write("templates/folder.html", &format!("{base}{HOME}"));
    site.write("templates/page.html", &format!("{base}{PAGE}"));
    let text = "---\ntitle: Post 6\ndate: 2026-01-06\n---\n\
                ![](photo-1.jpg)\n\n[The photograph](photo-1.jpg).\n";
    site.write("content/post-6/index.md", text);
    site.remove("content/post-3.md");
    let text = "Post 3 says this.\n\n![](photo-3.jpg)";
    site.write(
        "content/post-3/index.md",
        &post("Post 3", "2026-01-03", "one", text),
    );
    site.put("content/post-3/photo-3.jpg", &jpeg(32, 32));
    let moved = |from: &'static str, to: &'static str| {
        move |site: &Site| {
            let content = site.root().join("content");
            fs::rename(content.join(from), content.join(to)).unwrap();
        }
    };
    let built = through(
        &site,
        &[
            ("the post moved", &moved("post-6", "post-7")),
            ("the post moved back", &moved("post-7", "post-6")),
        ],
    );
    // The post, its neighbour, the home page listing it and the feed.
    assert_eq!((built[1].0, built[2].0), (4, 4), "{built:?}");
}

/// A picture a name reaches by its address gives way to one the name
/// reaches by its file, and a picture of another name changes nothing.
#[test]
fn a_picture_named_in_the_writing_follows_the_file_the_name_reaches_first() {
    let site = Site::new("reached-first");
    let text = "Post 2 says this.\n\n![](photo.jpg)";
    site.write(
        "content/notes/post-2.md",
        &post("Post 2", "2026-01-02", "one", text),
    );
    site.put("content/notes/post-2/photo.jpg", &jpeg(32, 32));
    let built = through(
        &site,
        &[
            ("a picture of another name", &|site| {
                site.put("content/notes/other.jpg", &jpeg(16, 16))
            }),
            ("a picture the name reaches first", &|site| {
                site.put("content/notes/photo.jpg", &jpeg(24, 16))
            }),
            ("the picture the name reaches first removed", &|site| {
                site.remove("content/notes/photo.jpg")
            }),
        ],
    );
    assert_eq!(built[1].0, 0, "{built:?}");
}

/// A picture nothing names added under `content/`, moved and removed.
const PICTURE_ELSEWHERE: [Edit; 3] = [
    ("a picture added", &|site| {
        site.put("content/pictures/added.jpg", &jpeg(16, 16))
    }),
    ("the picture moved", &|site| {
        let pictures = site.root().join("content/pictures");
        fs::rename(pictures.join("added.jpg"), pictures.join("moved.jpg")).unwrap();
    }),
    ("the picture removed", &|site| {
        site.remove("content/pictures/moved.jpg")
    }),
];

/// How many outputs each of [`PICTURE_ELSEWHERE`] builds on a site of
/// [`Site::new`] with `pages` written in it.
fn built_by_a_picture_elsewhere(name: &str, pages: &[(&str, &str)]) -> Vec<usize> {
    let site = Site::new(name);
    for (path, text) in pages {
        site.write(path, text);
    }
    let built = through(&site, &PICTURE_ELSEWHERE);
    built[1..].iter().map(|(built, _)| *built).collect()
}

/// A full URL reaches none of the site's pictures, so a page naming a
/// picture by one, in HTML with no `alt` or in Markdown, the site's piece
/// for a picture handed it too, builds again for no picture of the site's.
#[test]
fn a_picture_named_by_a_full_url_follows_no_picture_of_the_sites() {
    let none = built_by_a_picture_elsewhere("full-url-none", &[]);
    let html = "Post 2 says this.\n\n<img src=\"https://example.com/photo.jpg\">";
    let markdown = "Post 3 says this.\n\n![](https://example.com/photo.jpg)";
    let full = built_by_a_picture_elsewhere(
        "full-url",
        &[
            (
                "content/post-2.md",
                &post("Post 2", "2026-01-02", "one", html),
            ),
            (
                "content/post-3.md",
                &post("Post 3", "2026-01-03", "one", markdown),
            ),
            (
                "snippets/markdown/image.html",
                "<img src=\"{{ url }}\" alt=\"{{ alt }}\">\n",
            ),
        ],
    );
    assert_eq!(full, none);
}

/// A name that reaches no picture yet builds its page again once a picture
/// is added that it reaches, and once that picture moves or is removed.
#[test]
fn a_picture_named_before_it_is_added_follows_the_picture() {
    let none = built_by_a_picture_elsewhere("named-before-none", &[]);
    let html = "Post 2 says this.\n\n<img src=\"/pictures/added.jpg\">";
    let markdown = "Post 3 says this.\n\n![](../pictures/moved.jpg)";
    let named = built_by_a_picture_elsewhere(
        "named-before",
        &[
            (
                "content/post-2.md",
                &post("Post 2", "2026-01-02", "one", html),
            ),
            (
                "content/post-3.md",
                &post("Post 3", "2026-01-03", "one", markdown),
            ),
        ],
    );
    let more = named.iter().zip(&none).all(|(named, none)| named > none);
    assert!(more, "{named:?} against {none:?}");
}

/// A page linking a photograph shown elsewhere is held to whether the
/// photograph's original is published only where a page links it.
#[test]
fn a_link_to_a_photograph_follows_whether_its_original_waits_for_a_link() {
    let site = Site::new("original-waits");
    let text = "[The photograph](/post-6/photo-1.jpg) of post 6.";
    site.write(
        "content/post-2.md",
        &post("Post 2", "2026-01-02", "one", text),
    );
    let alone = "optimise: false\n";
    site.write("content/post-6/photo-1.jpg.yaml", alone);
    through(
        &site,
        &[
            ("the photograph given copies", &|site| {
                site.remove("content/post-6/photo-1.jpg.yaml")
            }),
            ("the photograph left alone", &|site| {
                site.write("content/post-6/photo-1.jpg.yaml", alone)
            }),
        ],
    );
}

/// A check that stops is kept for the next, as the language server keeps
/// it, so a name that reached no file decides what the next check builds
/// again.
#[test]
fn a_file_a_page_shows_removed_and_put_back() {
    let site = Site::new("file-put-back");
    site.write("templates/note.html", "{{ page.file('note.txt').text }}\n");
    site.write(
        "content/notes/index.md",
        "---\ntitle: Notes\ntype: note\n---\nNotes.\n",
    );
    site.write("content/notes/note.txt", "one\n");
    through(
        &site,
        &[
            ("the file removed", &|site| {
                site.remove("content/notes/note.txt")
            }),
            ("the file put back", &|site| {
                site.write("content/notes/note.txt", "one\n")
            }),
        ],
    );
}

#[cfg(unix)]
#[test]
fn a_page_replaced_by_a_link_or_a_folder() {
    let site = Site::new("page-replaced");
    let earlier = SystemTime::now() - Duration::from_secs(3600);
    let at = "content/post-2.md";
    through(
        &site,
        &[
            ("a page given an earlier time", &|site| {
                written_at(site, at, &post_2("this"), earlier)
            }),
            ("no edit", &|_| {}),
            ("a link to another page in its place", &|site| {
                site.remove(at);
                std::os::unix::fs::symlink("post-3.md", site.root().join(at)).unwrap();
            }),
            ("the page back", &|site| {
                site.remove(at);
                written_at(site, at, &post_2("this"), earlier);
            }),
            ("no edit", &|_| {}),
            ("a folder in its place", &|site| {
                site.remove(at);
                site.write(&format!("{at}/index.md"), &post_2("this"));
            }),
            ("the page back again", &|site| {
                fs::remove_dir_all(site.root().join(at)).unwrap();
                written_at(site, at, &post_2("this"), earlier);
            }),
        ],
    );
}

#[test]
fn a_template_a_snippet_and_a_stylesheet() {
    let Some(_counted) = counted(a_template_a_snippet_and_a_stylesheet) else {
        return;
    };
    let site = Site::new("templates");
    through(
        &site,
        &[
            ("a template", &|site| {
                site.write(
                    "templates/page.html",
                    &format!("{BASE}{PAGE}<footer></footer>\n"),
                )
            }),
            ("a snippet", &|site| {
                site.write("snippets/aside.html", "<aside><p>{{ text }}</p></aside>\n")
            }),
            ("a stylesheet", &|site| {
                site.write("assets/site.css", "body { margin: 1rem; }\n")
            }),
            ("a template added", &|site| {
                site.write("templates/post.html", &format!("{BASE}{PAGE}"))
            }),
        ],
    );
}

#[test]
fn templates_removed_until_pages_are_their_content_alone_and_added_back() {
    let site = Site::new("no-template");
    let page = format!("{BASE}{PAGE}");
    let redirect = site.read("templates/redirect.html");
    through(
        &site,
        &[
            ("the home template removed", &|site| {
                site.remove("templates/home.html")
            }),
            ("the page template removed", &|site| {
                site.remove("templates/page.html")
            }),
            ("the redirect template removed", &|site| {
                site.remove("templates/redirect.html")
            }),
        ],
    );
    let fresh = |path: &str| fs::read_to_string(site.top.join("fresh").join(path)).unwrap();
    assert_eq!(
        fresh("post-1/index.html"),
        "<p>Post 1 says this.</p>\n<p>And <a href=\"/post-1/\">the first</a>.</p>"
    );
    assert_eq!(
        fresh("old-6/index.html"),
        "<meta http-equiv=\"refresh\" content=\"0; url=https://example.org/post-6/\">\n\
         <a href=\"https://example.org/post-6/\">https://example.org/post-6/</a>\n"
    );
    through(
        &site,
        &[
            ("a page edited", &|site| {
                site.write(
                    "content/post-1.md",
                    &post(
                        "Post 1",
                        "2026-01-01",
                        "one",
                        "Post 1, and [post 2](/post-2/).",
                    ),
                )
            }),
            ("the page template added", &|site| {
                site.write("templates/page.html", &page)
            }),
            ("the redirect template added", &|site| {
                site.write("templates/redirect.html", &redirect)
            }),
        ],
    );
}

#[test]
fn a_pieces_file_added_and_removed() {
    let site = Site::new("pieces");
    let text = "Post 1 has a table.\n\n| a |\n|---|\n| 1 |\n{#x .wide}";
    site.write(
        "content/post-1.md",
        &post("Post 1", "2026-01-01", "one", text),
    );
    through(
        &site,
        &[
            ("a table's file added", &|site| {
                site.write(
                    "snippets/markdown/table.html",
                    "<table id=\"{{ id }}\">{% for row in rows %}<tr>\
                     {% for cell in row %}<td>{{ cell.body }}</td>{% endfor %}</tr>\
                     {% endfor %}</table>\n",
                )
            }),
            ("a table's file removed", &|site| {
                site.remove("snippets/markdown/table.html")
            }),
        ],
    );
}

#[test]
fn a_rule_narrowing_pictures_is_told_of_pages_kept_as_of_pages_built() {
    let site = Site::new("narrowed");
    let told = |round: &Round| {
        let problems = round.outcome.problems.iter();
        let names = problems.map(|problem| problem.kind.code().name());
        names
            .filter(|&name| name == "images-out-of-proportion")
            .count()
    };
    let (mut session, round) = Session::start(&Options {
        out: None,
        ..site.options()
    });
    site.same(&session, &round, "the first build");
    assert_eq!(told(&round), 0);

    site.write("assets/more.css", "img { max-width: 100%; }\n");
    let round = session.rebuild();
    site.same(&session, &round, "a rule narrowing pictures");
    assert_eq!(told(&round), 1);

    // The page showing the photograph is kept as it was built.
    let round = session.rebuild();
    site.same(&session, &round, "no edit");
    assert_eq!((told(&round), round.built), (1, 0));

    site.write(
        "content/post-6/index.md",
        "---\ntitle: Post 6\ndate: 2026-01-06\n---\nNo photograph.\n",
    );
    let round = session.rebuild();
    site.same(&session, &round, "the photograph no longer shown");
    assert_eq!(told(&round), 0);

    site.write(
        "content/post-6/index.md",
        "---\ntitle: Post 6\ndate: 2026-01-06\n---\n![](photo-1.jpg)\n",
    );
    let round = session.rebuild();
    site.same(&session, &round, "the photograph shown again");
    assert_eq!(told(&round), 1);

    site.write(
        "assets/more.css",
        "img { max-width: 100%; height: auto; }\n",
    );
    let round = session.rebuild();
    site.same(&session, &round, "the height left to the browser");
    assert_eq!(told(&round), 0);
}

#[test]
fn a_data_file_a_picture_and_what_describes_it() {
    let Some(_counted) = counted(a_data_file_a_picture_and_what_describes_it) else {
        return;
    };
    let site = Site::new("data");
    let built = through(
        &site,
        &[
            ("a data file", &|site| {
                site.write("data/people.yaml", "- name: Person 1\n- name: Person 3\n")
            }),
            ("a description", &|site| {
                site.write("content/post-6/photo-1.jpg.yaml", "alt: A photograph\n")
            }),
            ("a description changed", &|site| {
                site.write("content/post-6/photo-1.jpg.yaml", "alt: The photograph\n")
            }),
            ("a picture", &|site| {
                site.put("content/post-6/photo-1.jpg", &jpeg(64, 32))
            }),
            ("a description removed", &|site| {
                site.remove("content/post-6/photo-1.jpg.yaml")
            }),
        ],
    );
    assert!(built[2].0 < built[2].1, "{built:?}");
}

#[test]
fn the_settings_and_a_translation() {
    let Some(_counted) = counted(the_settings_and_a_translation) else {
        return;
    };
    let site = Site::new("settings");
    let translated = post("Beitrag 2", "2026-01-02", "eins", "Der zweite Beitrag.");
    through(
        &site,
        &[
            ("the settings", &|site| {
                site.write(
                    "statac.yaml",
                    &SETTINGS.replace("title: Site", "title: Site again"),
                )
            }),
            ("a translation", &|site| {
                site.write("content/de/post-2.md", &translated)
            }),
            ("a translation removed", &|site| {
                site.remove("content/de/post-1.md")
            }),
            ("pages a list shows", &|site| {
                site.write(
                    "statac.yaml",
                    &SETTINGS.replace("posts_per_page: 2", "posts_per_page: 4"),
                )
            }),
        ],
    );
}

#[test]
fn the_sites_own_words_for_a_language_added_edited_and_removed() {
    let Some(_counted) = counted(the_sites_own_words_for_a_language_added_edited_and_removed)
    else {
        return;
    };
    let site = Site::new("words");
    site.write("languages/de.yaml", "quotes: „ “ ‚ ‘\n");
    site.write(
        "content/de/post-1.md",
        &post("Beitrag 1", "2026-01-01", "eins", "Der \"erste\" Beitrag."),
    );
    site.write(
        "content/post-1.md",
        &post("Post 1", "2026-01-01", "one", "The \"first\" post."),
    );
    through(
        &site,
        &[
            ("the quotes", &|site| {
                site.write("languages/de.yaml", "quotes: » « › ‹\n")
            }),
            ("words for another language added", &|site| {
                site.write("languages/en.yaml", "quotes: « » ‹ ›\n")
            }),
            ("and removed", &|site| site.remove("languages/en.yaml")),
        ],
    );
}

/// A layout naming each look a date can take, in English and German.
const LOOKS: &str = "{{ page.date }}|{{ page.date | date(\"long\") }}|\
                     {{ page.date | date(\"short\") }}|{{ page.date | date(\"day\") }}|\
                     {{ page.date | date(\"stamp\") }}\n";

#[test]
fn a_date_named_by_its_look_follows_the_language_and_its_words() {
    let site = Site::new("looks");
    site.write("templates/looks.html", LOOKS);
    site.write(
        "content/post-1.md",
        "---\ntitle: Post 1\ndate: 2026-01-01 09:05\nlayout: looks\n---\nPost 1.\n",
    );
    site.write(
        "content/de/post-1.md",
        "---\ntitle: Beitrag 1\ndate: 2026-01-01 09:05\nlayout: looks\n---\nBeitrag 1.\n",
    );
    through(
        &site,
        &[
            ("the language's region", &|site| {
                site.write(
                    "statac.yaml",
                    &SETTINGS.replace("language: [en, de]", "language: [en-GB, de]"),
                )
            }),
            ("the site's own words", &|site| {
                site.write("languages/en.yaml", "am_pm: [a.m., p.m.]\n")
            }),
            ("a date format", &|site| {
                let settings = SETTINGS.replace("language: [en, de]", "language: [en-AU, de]");
                site.write(
                    "statac.yaml",
                    &format!("{settings}date_format: 31/12/2025\n"),
                )
            }),
            ("the words removed", &|site| {
                site.remove("languages/en.yaml")
            }),
        ],
    );
    let (fresh, _) = site.fresh(&site.options());
    let page = |path: &str| {
        let (_, bytes) = fresh.iter().find(|(name, _)| name == path).unwrap();
        String::from_utf8_lossy(bytes).into_owned()
    };
    assert_eq!(
        page("post-1/index.html"),
        "01/01/2026|1 January 2026|1 Jan 2026|1 Jan|1 Jan 2026, 9:05\u{202f}am\n"
    );
    assert_eq!(
        page("de/post-1/index.html"),
        "01/01/2026|1. Januar 2026|01.01.2026|1. Jan.|01.01.2026, 09:05\n"
    );
}

/// A sharing card described as the title on a background, and a layout
/// for posts that announces it.
const CARD: &str = "background: background.png\nfont: text.ttf\n\n\
                    title.text: \"{{ page.og_title }}\"\ntitle.place: centre\n\
                    title.size: up to 75\ntitle.colour: \"#F2E9D3\"\n";

const ANNOUNCED: &str = "{% if page.card is defined %}\
                         <meta property=\"og:image\" content=\"{{ page.card.url }}\">\
                         {% endif %}\n";

#[test]
fn a_sharing_card_and_what_it_is_drawn_from() {
    let Some(_counted) = counted(a_sharing_card_and_what_it_is_drawn_from) else {
        return;
    };
    let site = Site::new("card");
    site.write("templates/og.yaml", CARD);
    site.put("templates/og/background.png", &png(1200, 630, 40));
    site.put("templates/og/text.ttf", LATIN);
    site.write("templates/page.html", &format!("{BASE}{ANNOUNCED}{PAGE}"));
    let own = "---\ntitle: Post 2\ndate: 2026-01-02\ntags: [one]\nog_image: card.png\n---\n\
               Post 2 says this.\n";
    through(
        &site,
        &[
            ("a title a card shows", &|site| {
                site.write(
                    "content/post-2.md",
                    &post("Post 2 again", "2026-01-02", "one", "Post 2 says this."),
                )
            }),
            ("a picture of the page's own for its card", &|site| {
                site.put("content/card.png", &png(600, 315, 90));
                site.write("content/post-2.md", own);
            }),
            ("that picture changed", &|site| {
                site.put("content/card.png", &png(600, 315, 120))
            }),
            ("the card described otherwise", &|site| {
                site.write("templates/og.yaml", &CARD.replace("75", "60"))
            }),
            ("the card's background", &|site| {
                site.put("templates/og/background.png", &png(1200, 630, 60))
            }),
        ],
    );
}

#[test]
fn a_file_cards_are_drawn_with_written_within_the_step_is_known_by_its_bytes() {
    let site = Site::new("card-same-step");
    site.write("templates/og.yaml", CARD);
    site.put("templates/og/text.ttf", LATIN);
    site.write("templates/page.html", &format!("{BASE}{ANNOUNCED}{PAGE}"));
    // A time the round's clock is before, as a file written within the
    // step a disk's times were in as the round began has.
    let later = SystemTime::now() + Duration::from_secs(3600);
    let background = |site: &Site, grey| {
        site.put("templates/og/background.png", &png(1200, 630, grey));
        let path = site.root().join("templates/og/background.png");
        let file = fs::File::options().write(true).open(path).unwrap();
        file.set_modified(later).unwrap();
    };
    background(&site, 40);
    let built = through(
        &site,
        &[
            ("a title a card shows", &|site| {
                site.write(
                    "content/post-2.md",
                    &post("Post 2 again", "2026-01-02", "one", "Post 2 says this."),
                )
            }),
            ("no edit", &|_| {}),
            ("the background written again within the step", &|site| {
                background(site, 60)
            }),
            ("no edit", &|_| {}),
        ],
    );
    assert!(built[1].0 < built[1].1, "{built:?}");
    assert_eq!(built[2].0, 0, "{built:?}");
    assert_eq!(built[3].0, built[3].1, "{built:?}");
    assert_eq!(built[4].0, 0, "{built:?}");
}

#[test]
fn the_photographs_a_page_lists_follow_one_added_and_removed() {
    let Some(_counted) = counted(the_photographs_a_page_lists_follow_one_added_and_removed) else {
        return;
    };
    let site = Site::new("photographs");
    site.write(
        "templates/album.html",
        "{% for photo in page.images() %}{{ photo }}\n{% endfor %}",
    );
    site.write(
        "content/album/index.md",
        "---\ntitle: Album\ntype: album\n---\nPhotographs.\n",
    );
    site.put("content/album/photo-1.jpg", &jpeg(48, 32));
    through(
        &site,
        &[
            ("a photograph added beside the page", &|site| {
                site.put("content/album/photo-2.jpg", &jpeg(32, 48))
            }),
            ("and removed", &|site| {
                site.remove("content/album/photo-2.jpg")
            }),
        ],
    );
}

#[test]
fn an_error_introduced_and_fixed_leaves_the_last_site_until_it_is() {
    let site = Site::new("error");
    let broken = post(
        "Post 4",
        "2026-01-04",
        "one",
        "Post 4 calls for nothing the site has.\n\n@nothing()",
    );
    let fixed = post(
        "Post 4",
        "2026-01-04",
        "one",
        "Post 4 [leads somewhere](/post-5/).",
    );
    let (mut session, round) = Session::start(&Options {
        out: None,
        ..site.options()
    });
    site.same(&session, &round, "the first build");
    let before = files(session.folder());

    site.write("content/post-4.md", &broken);
    let round = session.rebuild();
    assert!(round.outcome.stopped());
    assert!(round.written.is_empty() && round.removed.is_empty());
    assert!(files(session.folder()) == before);
    site.same(&session, &round, "an error");

    site.write(
        "templates/page.html",
        &format!("{BASE}{PAGE}{{{{ page.nothing.at.all }}}}\n"),
    );
    let round = session.rebuild();
    assert!(round.outcome.stopped());
    assert!(files(session.folder()) == before);
    site.same(&session, &round, "a second error");

    site.write("templates/page.html", &format!("{BASE}{PAGE}"));
    site.write("content/post-4.md", &fixed);
    let round = session.rebuild();
    assert!(!round.outcome.stopped());
    // The post, and the pages and the feed that show its writing.
    assert_eq!(
        round.written,
        [
            "feed.xml",
            "page/2/index.html",
            "post-4/index.html",
            "tags/one/index.html"
        ]
    );
    site.same(&session, &round, "the fix");
}

#[test]
fn what_a_folder_hands_down_a_draft_and_an_old_address() {
    let site = Site::new("handed");
    let note = "---\ntitle: Note 1\ndate: 2026-02-01\n---\nA note.\n";
    let folder = |tags: &str| format!("---\ntitle: Notes\ntags: [{tags}]\n---\nThe notes.\n");
    let draft =
        "---\ntitle: Post 3\ndate: 2026-01-03\ntags: [one]\ndraft: true\n---\nUnfinished.\n";
    let moved = "---\ntitle: Post 6\ndate: 2026-01-06\nredirect_from: [/old-6/, /older-6/]\n---\n\
                 A photograph.\n\n![](photo-1.jpg)\n\n@aside(text='Beside the writing.')\n";
    through(
        &site,
        &[
            ("a folder added", &|site| {
                site.write("content/notes/index.md", &folder("one"));
                site.write("content/notes/note-1.md", note);
            }),
            ("what the folder hands down", &|site| {
                site.write("content/notes/index.md", &folder("two"))
            }),
            ("a draft", &|site| site.write("content/post-3.md", draft)),
            ("an old address", &|site| {
                site.write("content/post-6/index.md", moved)
            }),
        ],
    );
}

#[test]
fn a_folders_own_permalink_added_changed_and_removed() {
    let site = Site::new("folder-permalink");
    let folder = |permalink: &str| format!("---\ntitle: Notes\n{permalink}---\nThe notes.\n");
    for n in 1..=3 {
        site.write(
            &format!("content/notes/note-{n}.md"),
            &format!("---\ntitle: Note {n}\ndate: 2026-02-0{n}\n---\nNote {n}.\n"),
        );
    }
    site.put("content/notes/photo-1.jpg", &jpeg(48, 32));
    site.write("content/notes/index.md", &folder(""));
    through(
        &site,
        &[
            ("a permalink added", &|site| {
                site.write("content/notes/index.md", &folder("permalink: /writing/\n"))
            }),
            ("a permalink changed to a file", &|site| {
                site.write(
                    "content/notes/index.md",
                    &folder("permalink: /notes.html\n"),
                )
            }),
            ("the home page's added", &|site| {
                site.write(
                    "content/index.md",
                    "---\ntitle: Home\npermalink: /start/\n---\nThe home page.\n",
                )
            }),
            ("a permalink removed", &|site| {
                site.write("content/notes/index.md", &folder(""));
                site.write(
                    "content/index.md",
                    "---\ntitle: Home\n---\nThe home page.\n",
                )
            }),
        ],
    );
}

#[test]
fn a_field_naming_a_record_or_a_page_is_held_to_the_names_there_now() {
    let site = Site::new("named");
    let declared = "fields.first: one of data.items\nfields.second: one of folder.notes\n";
    site.write("statac.yaml", &format!("{SETTINGS}{declared}"));
    site.write("data/items.yaml", "item-1:\n  title: Item 1\n");
    site.write("content/notes/note-1.md", "# Note 1\n");
    site.write(
        "content/post-5.md",
        "---\ntitle: Post 5\ndate: 2026-01-05\nfirst: item-1\nsecond: note-1\n---\nPost 5.\n",
    );
    let (mut session, round) = Session::start(&Options {
        out: None,
        ..site.options()
    });
    assert!(!round.outcome.stopped(), "{}", site.said(&round.outcome));
    site.same(&session, &round, "the first build");
    let edits: [(bool, Edit); 6] = [
        (
            true,
            ("a record renamed", &|site| {
                site.write("data/items.yaml", "item-2:\n  title: Item 1\n")
            }),
        ),
        (
            false,
            ("the record named again", &|site| {
                site.write("data/items.yaml", "item-1:\n  title: Item 1\n")
            }),
        ),
        (
            true,
            ("a page renamed", &|site| {
                site.remove("content/notes/note-1.md");
                site.write("content/notes/note-2.md", "# Note 1\n");
            }),
        ),
        (
            false,
            ("a draft of the name", &|site| {
                site.write("content/notes/note-1.md", "---\ndraft: true\n---\n")
            }),
        ),
        (
            true,
            ("the table written as a list", &|site| {
                site.write("data/items.yaml", "- title: Item 1\n")
            }),
        ),
        (
            false,
            ("the table written by name", &|site| {
                site.write("data/items.yaml", "item-1:\n  title: Item 1\n")
            }),
        ),
    ];
    for (stops, (after, edit)) in edits {
        edit(&site);
        let round = session.rebuild();
        assert_eq!(round.outcome.stopped(), stops, "after {after}");
        site.same(&session, &round, after);
    }
}

#[test]
fn the_middle_of_redirects_followed_on_changed() {
    let site = Site::new("followed");
    site.write("content/moved-1.md", "---\nredirect_to: /moved-2/\n---\n");
    site.write("content/moved-2.md", "---\nredirect_to: /post-1/\n---\n");
    through(
        &site,
        &[
            ("where the middle sends readers", &|site| {
                site.write("content/moved-2.md", "---\nredirect_to: /post-2/\n---\n")
            }),
            (
                "the middle sending readers on from an old address",
                &|site| site.write("content/moved-2.md", "---\nredirect_to: /old-6/\n---\n"),
            ),
            ("the middle published", &|site| {
                site.write("content/moved-2.md", "---\ntitle: Moved 2\n---\n")
            }),
        ],
    );
}

#[test]
fn a_link_is_held_to_what_the_site_publishes_now() {
    let site = Site::new("links");
    let other = "---\ntitle: Page 1\n---\nA page.\n";
    let round_trip: &[Edit] = &[
        // Every post links the first, and reads nothing of it.
        ("the page linked removed", &|site| {
            site.remove("content/post-1.md")
        }),
        ("the page linked put back", &|site| {
            let text = "Post 1 says this.\n\nAnd [the first](/post-1/).";
            site.write(
                "content/post-1.md",
                &post("Post 1", "2026-01-01", "one", text),
            )
        }),
        ("a page added", &|site| {
            site.write("content/page-1.md", other)
        }),
    ];
    through(&site, round_trip);
}

#[test]
fn an_address_inside_the_site_moves_with_the_sites_path() {
    let site = Site::new("inside");
    let text = "[The first](@url(/post-1/)), <a href=\"@url(/post-1/)\">again</a>.\n\n\
                @aside(text='Beside the writing.')";
    site.write(
        "content/post-2.md",
        &post("Post 2", "2026-01-02", "one", text),
    );
    site.write(
        "snippets/aside.html",
        "<aside>{{ text }} <a href=\"{{ url('/post-1/') }}\">The first</a></aside>\n",
    );
    let under = |path: &'static str| {
        move |site: &Site| {
            let url = format!("url: https://example.org{path}");
            site.write(
                "statac.yaml",
                &SETTINGS.replace("url: https://example.org", &url),
            )
        }
    };
    through(
        &site,
        &[
            ("the site put under a path", &under("/blog/")),
            ("the site's path changed", &under("/notes/")),
            ("the site put back at the top", &under("")),
        ],
    );
}

#[test]
fn a_call_in_html_follows_the_snippet_it_names_coming_and_going() {
    let site = Site::new("call-in-html");
    site.write(
        "content/post-2.md",
        &post(
            "Post 2",
            "2026-01-02",
            "one",
            "Post 2 says this.\n\n<div>@aside(text='Beside it.')</div>",
        ),
    );
    through(
        &site,
        &[
            ("the snippet added", &|site| {
                site.write("snippets/aside.html", "<aside>{{ text }}</aside>\n")
            }),
            ("the snippet edited", &|site| {
                site.write("snippets/aside.html", "<aside>{{ text }}!</aside>\n")
            }),
            ("the snippet removed", &|site| {
                site.remove("snippets/aside.html")
            }),
        ],
    );
}

#[test]
fn a_call_in_html_inside_a_paragraph_follows_the_snippet_it_names_coming_and_going() {
    let site = Site::new("call-in-inline-html");
    site.write(
        "content/post-2.md",
        &post(
            "Post 2",
            "2026-01-02",
            "one",
            "Post 2 says <span>@aside(text='Beside it.')</span> this.",
        ),
    );
    through(
        &site,
        &[
            ("the snippet added", &|site| {
                site.write("snippets/aside.html", "<aside>{{ text }}</aside>\n")
            }),
            ("the snippet edited", &|site| {
                site.write("snippets/aside.html", "<aside>{{ text }}!</aside>\n")
            }),
            ("the snippet removed", &|site| {
                site.remove("snippets/aside.html")
            }),
        ],
    );
}

#[test]
fn what_a_kept_page_told_is_told_again_where_it_is_written() {
    let site = Site::new("told");
    let nowhere = post(
        "Post 4",
        "2026-01-04",
        "one",
        "Post 4 [leads nowhere](/post-9/).",
    );
    let early = post("Post 0", "2026-01-07", "two", "Post 0 says this.");
    let built = through(
        &site,
        &[
            ("a link that lands nowhere", &|site| {
                site.write("content/post-4.md", &nowhere)
            }),
            // Read before the page that told it, so its file is numbered
            // anew.
            ("a post added before it", &|site| {
                site.write("content/a-post.md", &early)
            }),
            ("a body elsewhere", &|site| {
                site.write("content/de/index.md", "---\ntitle: Start\n---\nAnders.\n")
            }),
        ],
    );
    assert!(built[3].0 < built[3].1, "{built:?}");
}

#[test]
fn a_layout_that_stops_showing_the_writing_and_a_page_that_loses_its_own() {
    let site = Site::new("hollow");
    let hollow = format!("{BASE}{{{{ page.title }}}}\n");
    let whole = format!("{BASE}{PAGE}");
    let empty = "---\ntitle: Post 2\ndate: 2026-01-02\ntags: [one]\n---\n";
    let written = post("Post 2", "2026-01-02", "one", "Post 2 says this.");
    let (mut session, _) = Session::start(&Options {
        out: None,
        ..site.options()
    });
    let layout = "built by `templates/page.html`";
    let edits: [(Edit, Option<&str>); 4] = [
        (
            ("a layout that shows no writing", &|site| {
                site.write("templates/page.html", &hollow)
            }),
            Some("7 pages"),
        ),
        (
            ("a page left with no writing", &|site| {
                site.write("content/post-2.md", empty)
            }),
            Some("6 pages"),
        ),
        (
            ("a page given writing", &|site| {
                site.write("content/post-2.md", &written)
            }),
            Some("7 pages"),
        ),
        (
            ("a layout that shows the writing", &|site| {
                site.write("templates/page.html", &whole)
            }),
            None,
        ),
    ];
    for ((after, edit), pages) in edits {
        edit(&site);
        let round = session.rebuild();
        site.same(&session, &round, after);
        let said = site.said(&round.outcome);
        match pages {
            Some(pages) => assert!(
                said.contains(&format!("Content never shown: {pages} {layout}")),
                "after {after}: {said}"
            ),
            None => assert!(!said.contains(layout), "after {after}: {said}"),
        }
    }
}

#[test]
fn a_round_says_what_it_wrote_and_removed() {
    let site = Site::new("written");
    let (mut session, round) = Session::start(&Options {
        out: None,
        ..site.options()
    });
    // Every file but the marker that says whose the folder is.
    let held: Vec<String> = files(session.folder())
        .into_iter()
        .map(|(name, _)| name)
        .filter(|name| name != ".statac-built")
        .collect();
    assert_eq!(round.written, held);
    assert_eq!(session.folder(), site.root().join(".statac").join("serve"));

    site.write(
        "content/post-5.md",
        &post("Post 5", "2026-01-05", "one", "Post 5 edited."),
    );
    let round = session.rebuild();
    assert!(
        round.written.contains(&"post-5/index.html".to_owned()),
        "{:?}",
        round.written
    );
    assert!(
        !round.written.contains(&"post-3/index.html".to_owned()),
        "{:?}",
        round.written
    );
    assert!(round.removed.is_empty(), "{:?}", round.removed);

    site.remove("content/post-5.md");
    let round = session.rebuild();
    // Its tag's posts fit on one page fewer without it.
    assert_eq!(
        round.removed,
        ["post-5/index.html", "tags/one/page/3/index.html"]
    );
    site.same(&session, &round, "a post removed");
}

/// A folder outside the site, holding a file of someone else's.
#[cfg(unix)]
fn outside(site: &Site) -> PathBuf {
    let folder = site.top.join("outside");
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join("index.html"), "someone else's").unwrap();
    folder
}

#[cfg(unix)]
fn untouched(folder: &Path) {
    let held = files(folder);
    assert_eq!(
        held.len(),
        1,
        "{:?}",
        held.iter().map(|(name, _)| name).collect::<Vec<_>>()
    );
    assert_eq!(
        held[0],
        ("index.html".to_owned(), b"someone else's".to_vec())
    );
}

#[cfg(unix)]
#[test]
fn nothing_is_written_through_a_link_standing_for_the_folder() {
    use std::os::unix::fs::symlink;
    for linked in [".statac/serve", ".statac"] {
        let site = Site::new(&format!("linked-{}", linked.len()));
        let outside = outside(&site);
        let link = site.root().join(linked);
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        symlink(&outside, &link).unwrap();
        let (mut session, round) = Session::start(&Options {
            out: None,
            ..site.options()
        });
        let said = site.said(&round.outcome);
        assert!(round.outcome.stopped(), "{said}");
        assert!(said.contains("Not Statac's folder"), "{said}");
        assert!(said.contains("is a link"), "{said}");
        assert!(round.written.is_empty());
        untouched(&outside);
        let round = session.rebuild();
        assert!(round.outcome.stopped());
        untouched(&outside);
    }
}

/// Starts a session, puts `link` in the built site in place of what is
/// there, leading to a folder outside the site or to the file in it, then
/// makes each of `edits` in turn: every round after must stop, having
/// written and removed nothing outside, until the session builds the site
/// whole again.
#[cfg(unix)]
fn with_a_link_put_in(name: &str, link: &str, to_file: bool, edit: &dyn Fn(&Site)) {
    use std::os::unix::fs::symlink;
    let site = Site::new(name);
    let outside = outside(&site);
    let (mut session, round) = Session::start(&Options {
        out: None,
        ..site.options()
    });
    assert!(!round.outcome.stopped());
    let link = session.folder().join(link);
    match link.is_dir() {
        true => fs::remove_dir_all(&link).unwrap(),
        false => fs::remove_file(&link).unwrap(),
    }
    let to = match to_file {
        true => outside.join("index.html"),
        false => outside.clone(),
    };
    symlink(to, &link).unwrap();

    edit(&site);
    let round = session.rebuild();
    let said = site.said(&round.outcome);
    assert!(round.outcome.stopped(), "{said}");
    assert!(said.contains("it is a link"), "{said}");
    untouched(&outside);

    // Built whole again, the folder is the session's own once more.
    let round = session.rebuild();
    assert!(!round.outcome.stopped(), "{}", site.said(&round.outcome));
    untouched(&outside);
    assert!(!fs::symlink_metadata(&link).is_ok_and(|at| at.is_symlink()));
    site.same(&session, &round, "a link removed");
}

#[cfg(unix)]
#[test]
fn nothing_is_written_through_a_link_put_in_place_of_a_folder() {
    let edited = post("Post 2", "2026-01-02", "one", "Post 2 says something else.");
    with_a_link_put_in("link-folder-write", "post-2", false, &|site| {
        site.write("content/post-2.md", &edited)
    });
}

#[cfg(unix)]
#[test]
fn nothing_is_removed_through_a_link_put_in_place_of_a_folder() {
    with_a_link_put_in("link-folder-remove", "post-2", false, &|site| {
        site.remove("content/post-2.md")
    });
}

#[cfg(unix)]
#[test]
fn nothing_is_written_through_a_link_put_in_place_of_a_file() {
    let edited = post("Post 2", "2026-01-02", "one", "Post 2 says something else.");
    with_a_link_put_in("link-file-write", "post-2/index.html", true, &|site| {
        site.write("content/post-2.md", &edited)
    });
}

#[cfg(unix)]
#[test]
fn nothing_is_removed_through_a_link_put_in_place_of_a_file() {
    with_a_link_put_in("link-file-remove", "post-2/index.html", true, &|site| {
        site.remove("content/post-2.md")
    });
}

#[test]
fn an_output_built_to_the_bytes_it_had_is_not_written_again() {
    let site = Site::new("unchanged");
    let (mut session, _) = Session::start(&Options {
        out: None,
        ..site.options()
    });
    // A comment in a template reaches no page.
    site.write(
        "templates/page.html",
        &format!("{BASE}{PAGE}{{# Nothing a page shows. #}}"),
    );
    let round = session.rebuild();
    assert!(round.built > 0);
    assert!(round.written.is_empty(), "{:?}", round.written);
    assert!(round.removed.is_empty(), "{:?}", round.removed);
    site.same(&session, &round, "a comment in a template");

    // Still the session's to write and to remove.
    site.remove("content/post-5.md");
    let round = session.rebuild();
    assert!(round.removed.contains(&"post-5/index.html".to_owned()));
    site.same(&session, &round, "a post removed");
}

#[test]
fn a_round_says_whether_its_pages_differ_only_by_a_stylesheets_name() {
    let site = Site::new("restyled");
    let (mut session, _) = Session::start(&Options {
        out: None,
        ..site.options()
    });
    site.write("assets/site.css", "body { margin: 2rem; }\n");
    let round = session.rebuild();
    assert!(round.restyled);
    assert!(round.written.iter().any(|file| file.ends_with(".css")));
    assert!(round.written.contains(&"index.html".to_owned()));
    site.same(&session, &round, "a stylesheet");

    site.write("assets/site.css", "body { margin: 3rem; }\n");
    site.write(
        "content/post-5.md",
        &post("Post 5", "2026-01-05", "one", "Post 5 edited."),
    );
    let round = session.rebuild();
    assert!(!round.restyled);
    site.same(&session, &round, "a stylesheet and a post");
}

/// The name the session's folder holds the site's own stylesheet under,
/// or its script where `ending` is `.js`.
fn published(session: &Session, ending: &str) -> String {
    let held = files(session.folder());
    let own = |name: &str| name.starts_with("site.") || name.starts_with("app.");
    let mut named = (held.iter()).filter(|(name, _)| own(name) && name.ends_with(ending));
    let (name, _) = named.next().expect("a file published under that ending");
    assert!(named.next().is_none(), "one file ends {ending}");
    name.clone()
}

/// The text of the file at `file` in the session's folder.
fn page(session: &Session, file: &str) -> String {
    fs::read_to_string(session.folder().join(file)).unwrap()
}

#[test]
fn a_stylesheet_edited_where_a_page_shows_its_address_twice() {
    let site = Site::new("style-twice");
    let preload = "<link rel=\"preload\" href=\"{{ asset('site.css') }}\" as=\"style\">\n";
    site.write("templates/page.html", &format!("{BASE}{preload}{PAGE}"));
    let (mut session, round) = Session::start(&Options {
        out: None,
        ..site.options()
    });
    site.same(&session, &round, "the first build");
    let was = published(&session, ".css");
    assert_eq!(page(&session, "post-2/index.html").matches(&was).count(), 2);

    site.write("assets/site.css", "body { margin: 2rem; }\n");
    let round = session.rebuild();
    site.same(&session, &round, "a stylesheet");
    let now = published(&session, ".css");
    assert_ne!(was, now);
    let post = page(&session, "post-2/index.html");
    assert_eq!(post.matches(&now).count(), 2, "{post}");
    assert!(!post.contains(&was), "{post}");
    assert!(round.restyled);
}

#[test]
fn a_stylesheet_edited_where_a_pages_writing_holds_the_name_it_had() {
    let site = Site::new("style-named");
    let (mut session, _) = Session::start(&Options {
        out: None,
        ..site.options()
    });
    let was = published(&session, ".css");
    let text = format!("The stylesheet was `{was}` and /{was} when this was written.");
    site.write(
        "content/post-2.md",
        &post("Post 2", "2026-01-02", "one", &text),
    );
    let round = session.rebuild();
    site.same(&session, &round, "a post naming the stylesheet");
    assert_eq!(page(&session, "post-2/index.html").matches(&was).count(), 3);

    site.write("assets/site.css", "body { margin: 2rem; }\n");
    let round = session.rebuild();
    site.same(&session, &round, "a stylesheet");
    let now = published(&session, ".css");
    assert_ne!(was, now);
    // Its writing still says what it said.
    let post = page(&session, "post-2/index.html");
    assert_eq!(post.matches(&was).count(), 2, "{post}");
    assert_eq!(post.matches(&now).count(), 1, "{post}");
    // A page that differs by more than the name is no page restyled.
    site.write("assets/site.css", "body { margin: 3rem; }\n");
    let round = session.rebuild();
    site.same(&session, &round, "a stylesheet again");
    assert_eq!(page(&session, "post-2/index.html").matches(&was).count(), 2);
}

#[test]
fn a_part_of_a_sass_stylesheet_edited() {
    let site = Site::new("style-sass");
    site.remove("assets/site.css");
    site.write(
        "assets/site.scss",
        "@use 'parts';\nbody { margin: parts.$gap; }\n",
    );
    site.write("assets/_parts.scss", "$gap: 1rem;\n");
    let (mut session, round) = Session::start(&Options {
        out: None,
        ..site.options()
    });
    assert!(!round.outcome.stopped(), "{}", site.said(&round.outcome));
    site.same(&session, &round, "the first build");
    let was = published(&session, ".css");
    assert!(page(&session, &was).contains("1rem"));

    site.write("assets/_parts.scss", "$gap: 2rem;\n");
    let round = session.rebuild();
    site.same(&session, &round, "a part of a stylesheet");
    let now = published(&session, ".css");
    assert_ne!(was, now);
    assert!(page(&session, &now).contains("2rem"));
    assert!(page(&session, "post-2/index.html").contains(&now));
    assert!(round.restyled);

    // A part that says the same builds the same stylesheet.
    site.write("assets/_parts.scss", "$gap: 2rem;\n// Said again.\n");
    let round = session.rebuild();
    site.same(&session, &round, "a part saying the same");
    assert_eq!(published(&session, ".css"), now);
    assert!(round.written.is_empty(), "{:?}", round.written);
}

#[test]
fn a_script_edited() {
    let site = Site::new("script");
    site.write("assets/app.js", "console.log(1);\n");
    site.write(
        "templates/page.html",
        &format!("{BASE}{{{{ js('app.js') }}}}\n{PAGE}"),
    );
    let (mut session, round) = Session::start(&Options {
        out: None,
        ..site.options()
    });
    assert!(!round.outcome.stopped(), "{}", site.said(&round.outcome));
    site.same(&session, &round, "the first build");
    let was = published(&session, ".js");
    assert!(page(&session, "post-2/index.html").contains(&was));

    site.write("assets/app.js", "console.log(2);\n");
    let round = session.rebuild();
    site.same(&session, &round, "a script");
    let now = published(&session, ".js");
    assert_ne!(was, now);
    let post = page(&session, "post-2/index.html");
    assert!(post.contains(&now) && !post.contains(&was), "{post}");
    // The home page links no script, and stands.
    assert!(!round.written.contains(&"index.html".to_owned()));
    assert!(round.written.contains(&"post-2/index.html".to_owned()));
    assert!(!round.restyled);
}

#[test]
fn javascript_written_in_a_called_snippet_is_listed_by_neither() {
    let site = Site::new("called");
    let (mut session, round) = Session::start(&Options {
        out: None,
        ..site.options()
    });
    site.same(&session, &round, "the first build");
    let listed = |round: &Round| {
        let root = site.root();
        let report = Report::new(round.outcome.sources(), &root, false);
        report.javascript(&round.outcome.javascript)
    };
    assert_eq!(listed(&round), "");

    site.write(
        "snippets/aside.html",
        "<aside onclick=\"run()\">{{ text }}</aside>\n<script>run()</script>\n",
    );
    let round = session.rebuild();
    site.same(&session, &round, "a script in a called snippet");
    assert_eq!(listed(&round), "");

    site.write(
        "snippets/markdown/link.html",
        "<a href=\"{{ url }}\" onclick=\"run()\">{{ body }}</a>\n",
    );
    let round = session.rebuild();
    site.same(&session, &round, "a script in a piece of the writing");
    assert!(
        listed(&round).contains("  Written in `snippets/markdown/link.html`, on "),
        "{}",
        listed(&round)
    );
    assert!(!listed(&round).contains("aside"), "{}", listed(&round));

    site.remove("snippets/markdown/link.html");
    site.write(
        "content/post-6/index.md",
        "---\ntitle: Post 6\ndate: 2026-01-06\nredirect_from: /old-6/\n---\n\
         @aside(text='Beside the writing.')\n\n<script>run()</script>\n",
    );
    let round = session.rebuild();
    site.same(&session, &round, "a script in the page calling the snippet");
    assert_eq!(
        listed(&round),
        "JavaScript the site carries:\n  Written in `content/post-6/index.md`, on 2 pages\n"
    );
}

#[test]
fn a_stylesheet_edited_with_a_post() {
    let site = Site::new("style-and-post");
    let (mut session, _) = Session::start(&Options {
        out: None,
        ..site.options()
    });
    let was = published(&session, ".css");
    let shorter = post("Post 5", "2026-01-05", "one", "Less.");
    let longer = post(
        "Post 3",
        "2026-01-03",
        "one",
        "Post 3 says this, and now a good deal more than it said.",
    );
    site.write("assets/site.css", "body { margin: 2rem; }\n");
    site.write("content/post-5.md", &shorter);
    site.write("content/post-3.md", &longer);
    let round = session.rebuild();
    site.same(&session, &round, "a stylesheet and two posts");
    let now = published(&session, ".css");
    assert_ne!(was, now);
    assert!(!round.restyled);
    assert!(round.removed.contains(&was), "{:?}", round.removed);
    for file in ["post-3/index.html", "post-5/index.html", "index.html"] {
        assert!(round.written.contains(&file.to_owned()), "{file}");
        assert!(page(&session, file).contains(&now), "{file}");
    }
    assert!(page(&session, "post-5/index.html").contains("Less."));

    // The stylesheet put back with the posts as they are.
    site.write("assets/site.css", "body { margin: 0; }\n");
    let round = session.rebuild();
    site.same(&session, &round, "the stylesheet put back");
    assert_eq!(published(&session, ".css"), was);
    assert!(round.restyled);
}

/// How many lines the file at `path` holds; none where it isn't there.
#[cfg(unix)]
fn lines(path: &Path) -> usize {
    fs::read_to_string(path).map_or(0, |text| text.lines().count())
}

#[cfg(unix)]
#[test]
fn the_command_before_a_build_runs_again_only_for_what_it_watches() {
    let site = Site::new("before");
    let commands = "before_build: echo ran >> ran.txt && cp styles/site.css assets/site.css\n\
                    before_build_watches: [styles/, tokens.txt]\n";
    site.write("statac.yaml", &format!("{SETTINGS}{commands}"));
    site.write("styles/site.css", "body { margin: 1rem; }\n");
    site.write("tokens.txt", "one\n");
    let ran = || lines(&site.root().join("ran.txt"));
    let (mut session, round) = Session::start(&Options {
        out: None,
        ..site.options()
    });
    assert!(!round.outcome.stopped(), "{}", site.said(&round.outcome));
    assert!(session.ran_before() && session.watches());
    assert_eq!(ran(), 1);
    // What the command wrote into the site is told, to be no save.
    let wrote = |round: &Round| -> Vec<String> {
        round.hooked.iter().map(|(file, _)| file.clone()).collect()
    };
    assert_eq!(wrote(&round), ["assets/site.css", "ran.txt"]);

    let changed = |files: &[&str]| -> Vec<String> { files.iter().map(|f| f.to_string()).collect() };
    site.write(
        "content/post-5.md",
        &post("Post 5", "2026-01-05", "one", "Post 5 edited."),
    );
    let round = session.rebuild_for(&changed(&["content/post-5.md"]));
    assert_eq!(ran(), 1, "a file it doesn't watch");
    assert!(round.hooked.is_empty());

    site.write("styles/site.css", "body { margin: 2rem; }\n");
    let round = session.rebuild_for(&changed(&["styles/site.css"]));
    assert_eq!(ran(), 2, "a file in a folder it watches");
    assert_eq!(wrote(&round), ["assets/site.css", "ran.txt"]);
    assert!(round.written.iter().any(|file| file.ends_with(".css")));
    let held = files(session.folder());
    assert!(
        held.iter()
            .any(|(name, bytes)| name.ends_with(".css") && bytes == b"body { margin: 2rem; }\n")
    );

    let round = session.rebuild_for(&changed(&["tokens.txt"]));
    assert_eq!(ran(), 3, "a file it watches");
    assert!(!round.outcome.stopped());
    // The command's own writing, come back as a save, runs nothing.
    session.rebuild_for(&changed(&["tokens.txt.old", "stylesheets/site.css"]));
    assert_eq!(ran(), 3, "names that only open as a watched one does");
}

#[cfg(unix)]
#[test]
fn a_file_the_command_before_a_build_writes_again_within_the_step_is_told() {
    let site = Site::new("before-same-step");
    let commands = "before_build: cp next.txt made.txt && touch -r later.txt made.txt\n\
                    before_build_watches: [next.txt]\n";
    site.write("statac.yaml", &format!("{SETTINGS}{commands}"));
    site.write("next.txt", "one\n");
    // A time the round's clock is before, as a file written within the
    // step a disk's times were in as the round began has.
    let later = SystemTime::now() + Duration::from_secs(3600);
    written_at(&site, "later.txt", "", later);
    let (mut session, round) = Session::start(&Options {
        out: None,
        ..site.options()
    });
    assert!(!round.outcome.stopped(), "{}", site.said(&round.outcome));
    let wrote = |round: &Round| -> Vec<String> {
        round.hooked.iter().map(|(file, _)| file.clone()).collect()
    };
    assert_eq!(wrote(&round), ["made.txt"]);

    // Written again at its length and given the same time.
    site.write("next.txt", "two\n");
    let round = session.rebuild_for(&["next.txt".to_owned()]);
    assert_eq!(wrote(&round), ["made.txt"]);
    let made = blake3::hash(b"two\n");
    assert_eq!(round.hooked[0].1, Some(made));
}

#[cfg(unix)]
#[test]
fn a_command_that_stops_stops_its_round_and_the_next_builds() {
    let site = Site::new("before-stops");
    let commands = "before_build: test ! -f styles/stop\n\
                    before_build_watches: [styles/]\n";
    site.write("statac.yaml", &format!("{SETTINGS}{commands}"));
    site.write("styles/site.css", "body { margin: 1rem; }\n");
    let (mut session, round) = Session::start(&Options {
        out: None,
        ..site.options()
    });
    assert!(!round.outcome.stopped(), "{}", site.said(&round.outcome));
    site.write("styles/stop", "");
    let round = session.rebuild_for(&["styles/stop".to_owned()]);
    assert!(round.outcome.stopped());
    let said = site.said(&round.outcome);
    assert!(
        said.contains("Hook stopped: `before_build` ended with exit code 1"),
        "{said}"
    );
    assert!(session.folder().join("index.html").is_file());

    site.remove("styles/stop");
    let round = session.rebuild_for(&["styles/stop".to_owned()]);
    assert!(!round.outcome.stopped(), "{}", site.said(&round.outcome));
}

#[cfg(unix)]
#[test]
fn the_command_after_a_build_runs_once_and_what_it_made_stays() {
    let site = Site::new("after");
    let ran = site.top.join("after.txt");
    let commands = format!(
        "after_build: test \"$STATAC_SERVE\" = yes && echo made >> \"$STATAC_OUT/made.txt\" \
         && mkdir \"$STATAC_OUT/search\" && echo index > \"$STATAC_OUT/search/index.txt\" \
         && echo ran >> \"{}\"\n\
         after_build_outputs: [search/, made.txt]\n",
        ran.display()
    );
    site.write("statac.yaml", &format!("{SETTINGS}{commands}"));
    site.write(
        "content/post-5.md",
        &post(
            "Post 5",
            "2026-01-05",
            "one",
            "See [what was made](/made.txt).",
        ),
    );
    let (mut session, round) = Session::start(&Options {
        out: None,
        ..site.options()
    });
    let said = site.said(&round.outcome);
    assert!(!round.outcome.stopped(), "{said}");
    assert!(!said.contains("Broken link"), "{said}");
    assert!(session.sets_after() && session.ran_after());
    let changed = round.outcome.hooks.after.unwrap();
    assert_eq!((changed.added, changed.removed), (2, 0));
    let mine = |file: &String| file == "made.txt" || file.starts_with("search/");
    assert!(!round.written.iter().any(mine), "{:?}", round.written);

    for n in 1..=10 {
        site.write(
            "content/post-4.md",
            &post("Post 4", "2026-01-04", "one", &format!("Edit {n}.")),
        );
        let round = session.rebuild();
        let said = site.said(&round.outcome);
        assert!(!round.outcome.stopped(), "round {n}: {said}");
        assert!(!said.contains("Broken link"), "round {n}: {said}");
        assert!(!said.contains("Nothing made"), "round {n}: {said}");
        assert!(round.outcome.hooks.after.is_none(), "round {n}");
        assert!(round.written.contains(&"post-4/index.html".to_owned()));
        assert!(!round.written.iter().any(mine), "{:?}", round.written);
        assert!(!round.removed.iter().any(mine), "{:?}", round.removed);
    }
    assert_eq!(lines(&ran), 1);
    let folder = session.folder().to_path_buf();
    let made = |path: &str| fs::read_to_string(folder.join(path)).ok();
    assert_eq!(made("made.txt").as_deref(), Some("made\n"));
    assert_eq!(made("search/index.txt").as_deref(), Some("index\n"));
    // A post removed and a stylesheet changed leave it too.
    site.remove("content/post-3.md");
    site.write("assets/site.css", "body { margin: 4rem; }\n");
    session.rebuild();
    assert_eq!(made("search/index.txt").as_deref(), Some("index\n"));
    assert_eq!(lines(&ran), 1);
}

#[cfg(unix)]
#[test]
fn the_command_after_a_build_waits_for_a_build_with_no_errors() {
    let site = Site::new("after-waits");
    let ran = site.top.join("after.txt");
    let commands = format!("after_build: echo ran >> \"{}\"\n", ran.display());
    site.write("statac.yaml", &format!("{SETTINGS}{commands}"));
    let broken = "---\ntitle: Post 5\ndate: 5/1/2026\n---\nPost 5.\n";
    let mended = post("Post 5", "2026-01-05", "one", "Post 5 mended.");
    site.write("content/post-5.md", broken);
    let (mut session, round) = Session::start(&Options {
        out: None,
        ..site.options()
    });
    assert!(round.outcome.stopped());
    assert!(session.sets_after() && !session.ran_after());
    assert_eq!(lines(&ran), 0);

    site.write("content/post-5.md", &mended);
    let round = session.rebuild();
    assert!(!round.outcome.stopped(), "{}", site.said(&round.outcome));
    assert!(round.outcome.hooks.after.is_some() && session.ran_after());
    assert_eq!(lines(&ran), 1);

    site.write("content/post-5.md", broken);
    session.rebuild();
    site.write("content/post-5.md", &mended);
    let round = session.rebuild();
    assert!(!round.outcome.stopped());
    assert_eq!(lines(&ran), 1, "not again after a later error");

    // Nor after settings that couldn't be read, where no command is known.
    let settings = fs::read_to_string(site.root().join("statac.yaml")).unwrap();
    site.write("statac.yaml", &format!("{settings}title: Site again\n"));
    assert!(session.rebuild().outcome.stopped());
    site.write("statac.yaml", &settings);
    let round = session.rebuild();
    assert!(!round.outcome.stopped());
    assert_eq!(lines(&ran), 1, "not again after an error in the settings");
}

/// A site with a draft, a post waiting for its day and a list both would
/// stand in.
fn with_drafts(name: &str) -> Site {
    let site = Site::new(name);
    site.write(
        "content/post-7.md",
        "---\ntitle: Post 7\ndate: 2026-01-07\ntags: [one, two]\ndraft: true\n---\nA draft.\n",
    );
    site.write(
        "content/post-8.md",
        &post("Post 8", "2026-12-25", "three", "Waiting for its day."),
    );
    site
}

#[test]
fn a_session_showing_drafts_leaves_what_a_build_with_drafts_leaves() {
    let site = with_drafts("drafts");
    let drafts = Options {
        drafts: true,
        ..site.options()
    };
    let (mut session, round) = Session::start(&Options {
        out: None,
        ..drafts.clone()
    });
    assert!(!round.outcome.stopped(), "{}", site.said(&round.outcome));
    let included = round.outcome.included;
    assert_eq!((included.drafts, included.waiting), (1, 1));
    assert!(session.folder().join("post-7/index.html").is_file());
    assert!(session.folder().join("post-8/index.html").is_file());
    site.same_as(&drafts, &session, &round, "the first build");
    // The pages a build leaves out are noted for whoever looks at them.
    let noted: Vec<(&str, bool, Option<&str>)> = (round.noted.iter())
        .filter(|noted| noted.draft || noted.waiting.is_some())
        .map(|noted| (noted.file.as_str(), noted.draft, noted.waiting.as_deref()))
        .collect();
    assert_eq!(
        noted,
        [
            ("post-7/index.html", true, None),
            ("post-8/index.html", false, Some("2026-12-25"))
        ]
    );

    let edits: [Edit; 4] = [
        ("a draft edited", &|site| {
            site.write(
                "content/post-7.md",
                "---\ntitle: Post 7\ndate: 2026-01-07\ntags: [two]\ndraft: true\n---\nEdited.\n",
            )
        }),
        ("a draft published", &|site| {
            site.write(
                "content/post-7.md",
                &post("Post 7", "2026-01-07", "two", "Published."),
            )
        }),
        ("a post made to wait", &|site| {
            site.write(
                "content/post-2.md",
                &post("Post 2", "2027-01-02", "one", "Waiting now."),
            )
        }),
        ("a waiting post removed", &|site| {
            site.remove("content/post-8.md")
        }),
    ];
    for (after, edit) in edits {
        edit(&site);
        let round = session.rebuild();
        site.same_as(&drafts, &session, &round, after);
    }
}

#[test]
fn a_session_asked_for_no_drafts_leaves_what_a_build_leaves() {
    let site = with_drafts("no-drafts");
    let (mut session, round) = Session::start(&Options {
        out: None,
        ..site.options()
    });
    assert!(!round.outcome.stopped(), "{}", site.said(&round.outcome));
    assert!(!session.folder().join("post-7").exists());
    assert!(!session.folder().join("post-8").exists());
    assert!(round.noted.iter().all(|noted| !noted.draft));
    site.same(&session, &round, "the first build");
    site.write(
        "content/post-7.md",
        &post("Post 7", "2026-01-07", "two", "Published."),
    );
    let round = session.rebuild();
    assert!(session.folder().join("post-7/index.html").is_file());
    site.same(&session, &round, "a draft published");
}

#[test]
fn two_sessions_of_one_site_each_build_into_a_folder_of_their_own() {
    let site = with_drafts("two-sessions");
    let drafts = Options {
        drafts: true,
        ..site.options()
    };
    let (mut showing, round) = Session::start(&Options {
        out: None,
        ..drafts.clone()
    });
    site.same_as(&drafts, &showing, &round, "the first session's first build");
    let (mut plain, round) = Session::start(&Options {
        out: None,
        ..site.options()
    });
    site.same(&plain, &round, "the second session's first build");
    assert_eq!(showing.folder(), site.root().join(".statac/serve"));
    assert_eq!(plain.folder(), site.root().join(".statac/serve-2"));
    site.write(
        "content/post-7.md",
        "---\ntitle: Post 7\ndate: 2026-01-07\ntags: [two]\ndraft: true\n---\nEdited.\n",
    );
    let round = showing.rebuild();
    site.same_as(&drafts, &showing, &round, "a draft edited");
    let round = plain.rebuild();
    site.same(&plain, &round, "a draft edited, for the second session");
    let round = round_of(&mut showing);
    site.same_as(&drafts, &showing, &round, "the second's rebuild");
    // A folder no running session holds is taken again.
    drop(showing);
    let (next, _) = Session::start(&Options {
        out: None,
        ..site.options()
    });
    assert_eq!(next.folder(), site.root().join(".statac/serve"));
}

/// A round of `session` with nothing changed since its last.
fn round_of(session: &mut Session) -> Round {
    let round = session.rebuild();
    assert_eq!(round.built, 0, "{:?}", round.written);
    round
}

#[test]
fn a_still_fetched_and_a_still_found_absent() {
    let Some(_counted) = counted(a_still_fetched_and_a_still_found_absent) else {
        return;
    };
    let site = Site::new("stills");
    site.write(
        "snippets/youtube.html",
        "{# takes address #}\n{% set video = page.youtube(address) %}\n\
         {% if video.thumbnail %}<img src=\"{{ video.thumbnail.src }}\">{% endif %}\n",
    );
    site.write(
        "content/post-7.md",
        &post(
            "Post 7",
            "2026-01-07",
            "one",
            "Post 7 shows two videos.\n\n@youtube(\"abcdefghijk\")\n\n@youtube(\"bcdefghijkl\")",
        ),
    );
    let record = |lines: &str| format!("statac fetched 1\n{lines}");
    let built = through(
        &site,
        &[
            ("a still fetched", &|site| {
                site.put("fetched/stills/youtube-abcdefghijk.jpg", &jpeg(48, 32));
                site.write(
                    "fetched/record",
                    &record("stills/youtube-abcdefghijk.jpg\t0123456789abcdef\t2026-10-04\n"),
                );
            }),
            ("a still found absent", &|site| {
                site.write(
                    "fetched/record",
                    &record(
                        "stills/youtube-abcdefghijk.jpg\t0123456789abcdef\t2026-10-04\n\
                         stills/youtube-bcdefghijkl.jpg\tabsent\t2026-10-04\n",
                    ),
                );
            }),
            ("the line saying absent deleted", &|site| {
                site.write(
                    "fetched/record",
                    &record("stills/youtube-abcdefghijk.jpg\t0123456789abcdef\t2026-10-04\n"),
                );
            }),
            ("a still deleted", &|site| {
                site.remove("fetched/stills/youtube-abcdefghijk.jpg")
            }),
        ],
    );
    // Each reaches only what shows the post's writing.
    for (built, outputs) in &built[1..] {
        assert!(*built > 0 && built < outputs, "{built:?}");
    }
}

#[test]
fn a_mention_written_changed_and_removed_rebuilds_only_the_pages_that_read_theirs() {
    let Some(_counted) =
        counted(a_mention_written_changed_and_removed_rebuilds_only_the_pages_that_read_theirs)
    else {
        return;
    };
    let site = Site::new("mentions");
    site.write("statac.yaml", &format!("{SETTINGS}webmentions: true\n"));
    site.write(
        "templates/mentioned.html",
        &format!(
            "{BASE}{PAGE}{{% for m in page.webmentions.comments %}}{{{{ m.kind }}}} \
             {{% if m.content %}}{{{{ m.content }}}}{{% endif %}}\
             {{% if m.avatar %}}<img src=\"{{{{ m.avatar.src }}}}\" alt=\"\">{{% endif %}}\
             {{% endfor %}}\n"
        ),
    );
    site.write(
        "content/post-7.md",
        "---\ntitle: Post 7\ndate: 2026-01-07\nlayout: mentioned\n---\nPost 7.\n",
    );
    let mention = |target: &str, more: &str| {
        format!(
            "kind: \"replied\"\nurl: \"https://a.example/post-1/\"\n\
             target: \"https://example.org/{target}/\"\nfetched: \"2026-10-04\"\n{more}"
        )
    };
    let face = "0123456789abcdef.jpg";
    let built = through(
        &site,
        &[
            ("a mention of a page that reads its own", &|site| {
                site.write(
                    "fetched/mentions/1.yaml",
                    &mention("post-7", "words: \"Words.\"\n"),
                );
            }),
            ("a mention of a page that never asks", &|site| {
                site.write("fetched/mentions/2.yaml", &mention("post-1", ""));
            }),
            // No page names a picture by its name until a mention gives it.
            ("a face fetched", &|site| {
                site.put(&format!("fetched/faces/{face}"), &jpeg(48, 48));
            }),
            ("a mention's words changed, and its face", &|site| {
                site.write(
                    "fetched/mentions/1.yaml",
                    &mention(
                        "post-7",
                        &format!("face: \"{face}\"\nwords: \"Other words.\"\n"),
                    ),
                );
            }),
            ("a mention of no page", &|site| {
                site.write("fetched/mentions/3.yaml", &mention("post-9", ""));
            }),
            ("a mention removed", &|site| {
                site.remove("fetched/mentions/1.yaml")
            }),
        ],
    );
    for (at, expected) in [(1, 1), (2, 0), (3, 0), (4, 1), (5, 0), (6, 1)] {
        assert_eq!(built[at].0, expected, "{at}: {built:?}");
    }
}

#[test]
fn a_new_day_builds_what_read_the_day() {
    let Some(_counted) = counted(a_new_day_builds_what_read_the_day) else {
        return;
    };
    let site = Site::new("midnight");
    site.write(
        "content/post-5.md",
        "---\ntitle: Post 5\ndate: 2026-01-05\nlayout: dated\n---\nPost 5.\n",
    );
    site.write(
        "templates/dated.html",
        "{{ site.today }} {{ page.title }}\n",
    );
    // Waiting on the first day, and published on the second.
    site.write(
        "content/post-7.md",
        &post("Post 7", "2026-10-05", "one", "Post 7."),
    );
    let day = |day: &str| Options {
        today: statac::date::read(day).ok(),
        ..site.options()
    };
    let (mut session, round) = Session::start(&Options {
        out: None,
        ..day("2026-10-04")
    });
    session.note_changes();
    assert!(!round.outcome.stopped(), "{}", site.said(&round.outcome));
    site.same_as(&day("2026-10-04"), &session, &round, "the first day");
    let folder = session.folder().to_path_buf();
    let read = |path: &str| fs::read_to_string(folder.join(path)).unwrap();
    assert_eq!(read("post-5/index.html"), "October 4, 2026 Post 5\n");
    assert!(!session.folder().join("post-7").exists());

    let round = session.rebuild();
    assert_eq!(round.built, 0, "the same day");

    session.set_today(statac::date::read("2026-10-05").ok());
    let round = session.rebuild();
    assert_eq!(read("post-5/index.html"), "October 5, 2026 Post 5\n");
    assert!(session.folder().join("post-7/index.html").is_file());
    assert!(
        round.built > 0 && round.built < round.outputs,
        "{} of {}",
        round.built,
        round.outputs
    );
    site.same_as(&day("2026-10-05"), &session, &round, "the next day");
}

/// The files a round gave an `id:` line.
fn ids(round: &Round) -> Vec<&str> {
    round.stamps.ids.iter().map(String::as_str).collect()
}

#[test]
fn an_id_is_written_once_for_a_post_new_since_the_site_was_published() {
    let site = Site::new("ids");
    site.write("statac.yaml", &format!("{SETTINGS}write_feed_ids: true\n"));
    let text = |path: &str| fs::read_to_string(site.root().join(path)).unwrap();
    let first = text("content/post-1.md");
    // Nothing kept of the feeds yet: which posts are new can't be told.
    let (mut session, round) = Session::start(&Options {
        out: None,
        ..site.options()
    });
    assert!(!round.outcome.stopped(), "{}", site.said(&round.outcome));
    assert!(round.stamps.unrecorded && ids(&round).is_empty());
    assert_eq!(text("content/post-1.md"), first);
    site.same(&session, &round, "the first build");

    // Published, and a post added: only the new one is given an id.
    assert!(build::run(&site.options()).published.is_some());
    site.write(
        "content/post-7.md",
        "---\r\ntitle: Post 7\r\ndate: 2026-01-07\r\n---\r\nPost 7.\r\n",
    );
    site.write(
        "content/2026-01-08-post-8.md",
        "# Post 8\n\nNo front matter.\n",
    );
    site.write(
        "content/post-9.md",
        "---\ntitle: Post 9\ndate: 2026-01-09\ndraft: true\n---\nA draft.\n",
    );
    let round = session.rebuild();
    assert!(!round.outcome.stopped(), "{}", site.said(&round.outcome));
    assert!(!round.stamps.unrecorded);
    assert_eq!(
        ids(&round),
        ["content/2026-01-08-post-8.md", "content/post-7.md"]
    );
    let seventh = text("content/post-7.md");
    let id = seventh
        .strip_prefix("---\r\ntitle: Post 7\r\ndate: 2026-01-07\r\nid: ")
        .and_then(|rest| rest.strip_suffix("\r\n---\r\nPost 7.\r\n"))
        .unwrap_or_else(|| panic!("{seventh:?}"));
    assert_eq!(id.len(), 36, "{id}");
    let eighth = text("content/2026-01-08-post-8.md");
    assert!(
        eighth.starts_with("---\nid: ")
            && eighth.ends_with("\n---\n# Post 8\n\nNo front matter.\n"),
        "{eighth:?}"
    );
    assert_eq!(text("content/post-1.md"), first);
    assert!(!text("content/post-9.md").contains("id:"));
    site.same(&session, &round, "ids written");

    // Never twice.
    for _ in 0..3 {
        let round = session.rebuild();
        assert!(ids(&round).is_empty() && !round.stamps.wrote());
    }
    assert_eq!(text("content/post-7.md"), seventh);

    // The feed publishes the post under the id written.
    assert!(build::run(&site.options()).published.is_some());
    let round = session.rebuild();
    assert!(ids(&round).is_empty());
    assert_eq!(text("content/post-7.md"), seventh);
}

#[test]
fn a_post_that_moved_is_given_the_id_it_had_and_nothing_is_said_of_it() {
    let site = Site::new("ids-moved");
    assert!(build::run(&site.options()).published.is_some());
    let moved =
        "---\ntitle: Post 2\ndate: 2026-01-02\ntags: [one]\npermalink: /second/\n---\nPost 2.\n";
    site.write("content/post-2.md", moved);
    // Left off, the move is told and nothing is written.
    let (mut session, round) = Session::start(&Options {
        out: None,
        ..site.options()
    });
    let said = site.said(&round.outcome);
    assert!(said.contains("Feed id changed"), "{said}");
    assert!(ids(&round).is_empty());

    site.write("statac.yaml", &format!("{SETTINGS}write_feed_ids: true\n"));
    let round = session.rebuild();
    let said = site.said(&round.outcome);
    assert!(!round.outcome.stopped(), "{said}");
    assert_eq!(ids(&round), ["content/post-2.md"]);
    assert!(!said.contains("Feed id changed"), "{said}");
    let text = fs::read_to_string(site.root().join("content/post-2.md")).unwrap();
    let id = text
        .strip_prefix(
            "---\ntitle: Post 2\ndate: 2026-01-02\ntags: [one]\npermalink: /second/\nid: ",
        )
        .and_then(|rest| rest.strip_suffix("\n---\nPost 2.\n"))
        .unwrap_or_else(|| panic!("{text:?}"));
    let feed = fs::read_to_string(site.top.join("fresh/feed.xml")).unwrap();
    assert!(!feed.contains("/second/"), "the feed as last published");
    site.same(&session, &round, "an id for a post that moved");
    let _ = id;
    assert!(ids(&session.rebuild()).is_empty());
}

/// What a round stamped: each file, its field and the date written.
fn stamped(round: &Round) -> Vec<(&str, &str, &str)> {
    let stamped = round.stamps.stamped.iter();
    stamped
        .map(|one| (one.file.as_str(), one.field.as_str(), one.written.as_str()))
        .collect()
}

#[test]
fn a_stamp_is_written_before_the_site_is_built() {
    let site = Site::new("stamp");
    let text = |path: &str| fs::read_to_string(site.root().join(path)).unwrap();
    // One waiting as the session starts. The site's day is Sunday 4
    // October 2026.
    site.write(
        "content/post-7.md",
        "---\ntitle: Post 7\ndate: =yesterday\ntags: [one]\n---\nPost 7 says this.\n",
    );
    let (mut session, round) = Session::start(&Options {
        out: None,
        ..site.options()
    });
    assert!(!round.outcome.stopped(), "{}", site.said(&round.outcome));
    assert_eq!(
        stamped(&round),
        [("content/post-7.md", "date", "2026-10-03")]
    );
    assert_eq!(
        text("content/post-7.md"),
        "---\ntitle: Post 7\ndate: 2026-10-03\ntags: [one]\n---\nPost 7 says this.\n"
    );
    site.same(&session, &round, "a stamp as the session starts");

    // Two saved in one file, one of them the present minute, which a day
    // fixed for the run puts at its midnight.
    site.write(
        "content/post-8.md",
        "---\r\ntitle: Post 8\r\ndate: \"=today 09:30\"\r\nupdated: =now\r\n---\r\nPost 8.\r\n",
    );
    let round = session.rebuild();
    assert_eq!(
        stamped(&round),
        [
            ("content/post-8.md", "date", "2026-10-04 09:30"),
            ("content/post-8.md", "updated", "2026-10-04 00:00")
        ]
    );
    assert_eq!(
        text("content/post-8.md"),
        "---\r\ntitle: Post 8\r\ndate: 2026-10-04 09:30\r\nupdated: 2026-10-04 00:00\r\n---\r\n\
         Post 8.\r\n"
    );
    assert!(round.written.contains(&"post-8/index.html".to_owned()));
    site.same(&session, &round, "two stamps saved");

    // With none waiting, nothing is written and nothing built.
    let round = session.rebuild();
    assert!(!round.stamps.wrote() && stamped(&round).is_empty());
    assert_eq!(round.built, 0);
    site.same(&session, &round, "no stamp");

    // A post stamped with a day to come waits for it, as one dated by
    // hand does.
    site.write(
        "content/post-9.md",
        "---\ntitle: Post 9\ndate: =monday\n---\nPost 9.\n",
    );
    let round = session.rebuild();
    assert_eq!(
        stamped(&round),
        [("content/post-9.md", "date", "2026-10-05")]
    );
    assert!(!session.folder().join("post-9").exists());
    site.same(&session, &round, "a stamp for a day to come");

    // A value meant as a stamp and not written as one stops the round,
    // and is left as written.
    let misspelt = "---\ntitle: Post 9\ndate: =Monday\n---\nPost 9.\n";
    site.write("content/post-9.md", misspelt);
    let round = session.rebuild();
    assert!(round.outcome.stopped() && stamped(&round).is_empty());
    assert_eq!(text("content/post-9.md"), misspelt);
    site.same(&session, &round, "a stamp misspelt");
}

#[test]
fn a_stamp_waits_while_the_settings_have_an_error() {
    let site = Site::new("unsettled");
    let (mut session, round) = Session::start(&Options {
        out: None,
        ..site.options()
    });
    site.same(&session, &round, "the first build");
    let waiting = "---\ntitle: Post 7\ndate: =today\n---\nPost 7.\n";
    site.write("content/post-7.md", waiting);
    site.write("statac.yaml", &format!("{SETTINGS}title: Site again\n"));
    let round = session.rebuild();
    assert!(round.outcome.stopped());
    assert!(round.stamps.unsettled && !round.stamps.wrote());
    let text = fs::read_to_string(site.root().join("content/post-7.md")).unwrap();
    assert_eq!(text, waiting);
    site.same(&session, &round, "a stamp and an error in the settings");

    site.write("statac.yaml", SETTINGS);
    let round = session.rebuild();
    assert!(!round.outcome.stopped(), "{}", site.said(&round.outcome));
    assert!(!round.stamps.unsettled);
    assert_eq!(
        stamped(&round),
        [("content/post-7.md", "date", "2026-10-04")]
    );
    site.same(&session, &round, "the settings mended");
}

#[cfg(unix)]
#[test]
fn a_stamp_in_a_page_kept_as_a_link_is_told_and_left() {
    let site = Site::new("stamp-link");
    let (mut session, round) = Session::start(&Options {
        out: None,
        ..site.options()
    });
    site.same(&session, &round, "the first build");
    let waiting = "---\ntitle: Post 7\ndate: =today\n---\nPost 7.\n";
    site.write("content/.kept/post-7.md", waiting);
    std::os::unix::fs::symlink(
        site.root().join("content/.kept/post-7.md"),
        site.root().join("content/post-7.md"),
    )
    .unwrap();
    let round = session.rebuild();
    assert!(round.outcome.stopped() && !round.stamps.wrote());
    let refused: Vec<String> = (round.stamps.refused.iter())
        .map(|problem| problem.headline())
        .collect();
    assert_eq!(refused, ["Can't write `content/post-7.md`: it is a link"]);
    let text = fs::read_to_string(site.root().join("content/.kept/post-7.md")).unwrap();
    assert_eq!(text, waiting);
    site.same(&session, &round, "a stamp behind a link");
}

#[test]
fn pages_chosen_from_every_page_by_a_field_follow_the_field() {
    let Some(_counted) = counted(pages_chosen_from_every_page_by_a_field_follow_the_field) else {
        return;
    };
    let site = Site::new("chosen");
    // Each page lists the pages that ask to be in the menu, those of its
    // own language, counts those that don't and those of another layout
    // than the home page's, and lists those ranked past the first.
    let menu = "<menu>{% for entry in site.pages | selectattr('menu') \
                | selectattr('language', 'eq', page.language) %}\
                <a href=\"{{ entry.url }}\">{{ entry.title }}</a>{% endfor %}\
                {{ site.pages | rejectattr('menu') | list | length }} \
                {{ site.pages | rejectattr('layout', 'eq', 'home') | list | length }} \
                {% for entry in site.pages | selectattr('rank', '>', 1) %}{{ entry.url }} {% endfor %}\
                </menu>\n";
    site.write("templates/page.html", &format!("{BASE}{menu}{PAGE}"));
    site.write("templates/home.html", &format!("{BASE}{menu}{HOME}"));
    let page = |more: &str| format!("---\ntitle: Page 1\n{more}---\nA page.\n");
    let built = through(
        &site,
        &[
            ("a page", &|site| site.write("content/page-1.md", &page(""))),
            ("into the menu", &|site| {
                site.write("content/page-1.md", &page("menu: true\nrank: 2\n"))
            }),
            ("another in another language", &|site| {
                site.write("content/de/page-2.md", &page("menu: true\n"))
            }),
            ("out of the menu", &|site| {
                site.write("content/page-1.md", &page("menu: false\nrank: 1\n"))
            }),
            ("a layout of its own", &|site| {
                site.write("content/page-1.md", &page("layout: home\n"))
            }),
            ("the page deleted", &|site| {
                site.remove("content/de/page-2.md")
            }),
        ],
    );
    // A page joining the menu is shown on every page.
    let outputs = built[2].1;
    assert!(built[2].0 * 2 > outputs, "{built:?}");
}

#[test]
fn pages_chosen_from_every_page_by_what_some_write_follow_those_pages() {
    let site = Site::new("chosen-writers");
    // Each page shows the first page asking to be in the menu, how many
    // pages do and how many don't, the pages written to be wide and how
    // many aren't, and reads nothing else of any page.
    let shown = "<title>{{ headline(page) }}</title>\n\
                 <menu>{% for entry in site.pages | selectattr('menu') %}\
                 {% if loop.first %}{{ entry.url }}{% endif %}{% endfor %} \
                 {{ site.pages | selectattr('menu') | list | length }} \
                 {{ site.pages | rejectattr('menu') | list | length }}</menu>\n\
                 {{ site.pages | rejectattr('layout', 'eq', 'wide') | list | length }} \
                 {% for entry in site.pages | selectattr('layout', 'eq', 'wide') %}\
                 {{ entry.url }} {{ entry.language }};{% endfor %}\n{{ page.content }}\n";
    for template in ["home", "folder", "page", "wide"] {
        site.write(&format!("templates/{template}.html"), shown);
    }
    let page = |n: u32, more: &str| format!("---\ntitle: Page {n}\n{more}---\nA page.\n");
    let home = site.read("content/index.md");
    through(
        &site,
        &[
            ("two pages in the menu", &|site| {
                site.write("content/page-1.md", &page(1, "menu: true\n"));
                site.write("content/page-2.md", &page(2, "menu: true\n"))
            }),
            ("the second put before the first", &|site| {
                site.write(
                    "content/page-2.md",
                    &page(2, "menu: true\npermalink: /0/\n"),
                )
            }),
            ("the second out of the menu", &|site| {
                site.write(
                    "content/page-2.md",
                    &page(2, "menu: false\npermalink: /0/\n"),
                )
            }),
            ("the home and its later pages in the menu", &|site| {
                site.write(
                    "content/index.md",
                    &home.replace("title:", "menu: true\ntitle:"),
                )
            }),
            ("a post giving the home another page", &|site| {
                site.write(
                    "content/post-7.md",
                    &post("Post 7", "2026-01-07", "one", "Post 7."),
                )
            }),
            ("a page written wide", &|site| {
                site.write("content/page-1.md", &page(1, "layout: wide\n"))
            }),
            ("a German page written wide", &|site| {
                site.write("content/de/page-3.md", &page(3, "layout: wide\n"))
            }),
            ("the German page made English", &|site| {
                site.remove("content/de/page-3.md");
                site.write("content/page-3.md", &page(3, "layout: wide\n"))
            }),
            ("a page written as wide but not as text", &|site| {
                site.write("content/page-1.md", &page(1, "layout: [wide]\n"))
            }),
            ("the page written wide again", &|site| {
                site.write("content/page-1.md", &page(1, "layout: \"wide\"\n"))
            }),
            ("a page writing neither", &|site| {
                site.write("content/page-4.md", &page(4, ""))
            }),
            ("that page removed", &|site| {
                site.remove("content/page-4.md")
            }),
        ],
    );
}

#[test]
fn every_page_a_template_walks_follows_which_pages_are_published_and_where() {
    let site = Site::empty("every-page");
    site.write("statac.yaml", "title: Site\nlanguage: en\ntimezone: UTC\n");
    // Each page counts the pages published and shows where the last
    // stands, and reads nothing else of any other page.
    let shown = "{{ site.pages | length }} {% for entry in site.pages %}\
                 {% if loop.last %}{{ entry.url }}{% endif %}{% endfor %}\n";
    for template in ["home", "folder", "page"] {
        site.write(&format!("templates/{template}.html"), shown);
    }
    site.write("content/index.md", "---\ntitle: Home\n---\n");
    site.write("content/page-1.md", "---\ntitle: Page 1\n---\nA page.\n");
    let notes = |more: &str| format!("---\ntitle: Notes\n{more}---\n");
    let note = |n: u32, more: &str| {
        format!("---\ntitle: Note {n}\ndate: 2026-01-0{n}\n{more}---\nA note.\n")
    };
    site.write("content/notes/index.md", &notes(""));
    site.write("content/notes/note-1.md", &note(1, ""));
    site.write("content/notes/note-2.md", &note(2, ""));
    through(
        &site,
        &[
            ("a note put last", &|site| {
                site.write("content/notes/note-1.md", &note(1, "permalink: /zz/\n"))
            }),
            ("the notes' page publishing nothing", &|site| {
                site.write("content/notes/index.md", &notes("index_page: false\n"))
            }),
            ("the notes' page published again", &|site| {
                site.write("content/notes/index.md", &notes(""))
            }),
            ("the notes on a page each", &|site| {
                site.write("content/notes/index.md", &notes("posts_per_page: 1\n"))
            }),
            ("the notes on one page", &|site| {
                site.write("content/notes/index.md", &notes(""))
            }),
        ],
    );
}

#[test]
fn pages_chosen_by_a_field_a_folder_hands_down_follow_the_folder() {
    let site = Site::new("chosen-handed");
    // Each page lists the pages that ask to be in the menu, and reads
    // nothing else the folder's own page says.
    let menu = "<!doctype html>\n<title>{{ headline(page) }}</title>\n\
                <menu>{% for entry in site.pages | selectattr('menu') %}\
                <a href=\"{{ entry.url }}\">{{ entry.title }}</a>{% endfor %}</menu>\n\
                {{ page.content }}\n";
    for template in ["home", "folder", "page"] {
        site.write(&format!("templates/{template}.html"), menu);
    }
    let folder = |handed: &str| format!("---\ntitle: Notes\n{handed}---\nThe notes.\n");
    through(
        &site,
        &[
            ("a folder", &|site| {
                site.write("content/notes/index.md", &folder(""));
                site.write(
                    "content/notes/note-1.md",
                    "---\ntitle: Note 1\n---\nA note.\n",
                )
            }),
            ("the folder handing its pages into the menu", &|site| {
                site.write("content/notes/index.md", &folder("pages.menu: true\n"))
            }),
            ("the folder handing them out of it", &|site| {
                site.write("content/notes/index.md", &folder("pages.menu: false\n"))
            }),
        ],
    );
}

#[test]
fn pages_chosen_and_put_in_order_once_for_the_site_follow_what_they_turn_on() {
    // Each asked on every page of a site of its own, and shown so that
    // nothing else the page reads turns on the pages left out: by a tag
    // and a folder where the page's language has them, by a field, a
    // title and an address, and in three orders.
    let asked = [
        "{% if page.language != 'de' %}{{ site.posts | tagged('one') | length }}{% endif %}",
        "{% if page.language != 'de' %}{{ site.pages | in('blog') | length }}{% endif %}",
        "{{ site.pages | where('kind', 'long') | length }}",
        "{{ site.pages | where('month', '10') | length }}",
        "{{ site.posts | selectattr('title', 'eq', 'Page 2') | length }}",
        "{{ site.pages | selectattr('url', 'startingwith', '/blog/') | length }}",
        "{{ (site.posts | sort(attribute='title') | first).url }}",
        "{{ (site.pages | newest_first | first).url }}",
        "{{ site.posts | selectattr('kind') | sort(attribute='kind', reverse=true) | length }}",
    ];
    let page = |title: &str, more: &str| format!("---\ntitle: {title}\n{more}---\nA page.\n");
    for (at, asked) in asked.iter().enumerate() {
        let site = Site::new(&format!("chosen-once-{at}"));
        let asked = format!("<p>{asked}</p>\n");
        site.write("templates/page.html", &format!("{BASE}{asked}{PAGE}"));
        site.write("templates/post.html", &format!("{BASE}{asked}{PAGE}"));
        site.write("templates/home.html", &format!("{BASE}{asked}{HOME}"));
        let more = "date: 2026-07-01\nkind: brief\n";
        site.write("content/blog/post-7.md", &page("Page 7", more));
        through(
            &site,
            &[
                ("a post", &|site| {
                    site.write(
                        "content/blog/post-8.md",
                        &page("Page 1", "date: 2026-10-01\n"),
                    )
                }),
                ("a tag", &|site| {
                    let more = "date: 2026-10-01\ntags: [one]\n";
                    site.write("content/blog/post-8.md", &page("Page 1", more))
                }),
                ("a field", &|site| {
                    let more = "date: 2026-10-01\ntags: [one]\nkind: long\n";
                    site.write("content/blog/post-8.md", &page("Page 1", more))
                }),
                ("another title", &|site| {
                    let more = "date: 2026-10-01\ntags: [one]\nkind: long\n";
                    site.write("content/blog/post-8.md", &page("Page 2", more))
                }),
                ("another, earlier", &|site| {
                    let more = "date: 2026-09-01\ntags: [one]\nkind: brief\n";
                    site.write("content/blog/post-9.md", &page("Page 0", more))
                }),
                ("another day", &|site| {
                    let more = "date: 2026-08-01\nkind: long\n";
                    site.write("content/blog/post-8.md", &page("Page 2", more))
                }),
                // A post shown nowhere so far comes first in each order.
                ("an earlier post named the first", &|site| {
                    let more = "date: 2026-07-01\nkind: wide\n";
                    site.write("content/blog/post-7.md", &page("A page", more))
                }),
                ("and made the newest", &|site| {
                    let more = "date: 2026-10-02\nkind: wide\n";
                    site.write("content/blog/post-7.md", &page("A page", more))
                }),
                ("a post deleted", &|site| {
                    site.remove("content/blog/post-9.md")
                }),
            ],
        );
    }
}

#[test]
fn a_page_that_reads_fields_past_counting_follows_every_one() {
    let site = Site::new("many-fields");
    // More reads of fields than an output holds one by one, then a field
    // of every page.
    let many = "{% for n in range(1100) %}{% if page.title %}{% endif %}{% endfor %}\
                <ul>{% for entry in site.pages if entry.shown is defined %}\
                <li>{{ entry.url }} {{ entry.shown }}</li>{% endfor %}</ul>\n";
    site.write("templates/page.html", &format!("{BASE}{many}{PAGE}"));
    site.write("templates/home.html", &format!("{BASE}{many}{HOME}"));
    let page = |more: &str| format!("---\ntitle: Page 1\n{more}---\nA page.\n");
    through(
        &site,
        &[
            ("a page", &|site| site.write("content/page-1.md", &page(""))),
            ("a field", &|site| {
                site.write("content/page-1.md", &page("shown: one\n"))
            }),
            ("the field changed", &|site| {
                site.write("content/page-1.md", &page("shown: two\n"))
            }),
            ("another page", &|site| {
                site.write("content/page-2.md", &page("shown: three\n"))
            }),
            ("the page deleted", &|site| site.remove("content/page-1.md")),
        ],
    );
}

#[test]
fn posts_and_their_tags_listed() {
    let Some(_counted) = counted(posts_and_their_tags_listed) else {
        return;
    };
    let site = Site::listing("listed-posts");
    let post_2 = |title: &str, tags: &str, text: &str| post(title, "2026-01-02", tags, text);
    let built = through(
        &site,
        &[
            ("a line of a post", &|site| {
                let text = post_2("Post 2", "one", "Post 2 says something else.");
                site.write("content/posts/post-2.md", &text)
            }),
            ("a post's title", &|site| {
                let text = post_2("Post 2 again", "one", "Post 2 says something else.");
                site.write("content/posts/post-2.md", &text)
            }),
            ("a new tag", &|site| {
                site.write("content/posts/post-2.md", &listed_post(2, "one, three"))
            }),
            ("the new tag removed", &|site| {
                site.write("content/posts/post-2.md", &listed_post(2, "one"))
            }),
            ("a tag another post has", &|site| {
                site.write("content/posts/post-2.md", &listed_post(2, "one, two"))
            }),
            ("a post added", &|site| {
                site.write("content/posts/post-9.md", &listed_post(9, "two"))
            }),
            ("the post removed", &|site| {
                site.remove("content/posts/post-9.md")
            }),
            ("a tag no other post has", &|site| {
                site.write("content/posts/post-2.md", &listed_post(2, "one, three"))
            }),
            ("the tag spelt with a capital", &|site| {
                site.write("content/posts/post-2.md", &listed_post(2, "one, Three"))
            }),
            ("the tag renamed", &|site| {
                site.write("content/posts/post-2.md", &listed_post(2, "one, four"))
            }),
            ("a tag every post has renamed on one", &|site| {
                site.write("content/posts/post-2.md", &listed_post(2, "five, four"))
            }),
            ("a post moved to the notes", &|site| {
                site.remove("content/posts/post-4.md");
                site.write("content/notes/post-4.md", &listed_post(4, "one"))
            }),
            ("and back", &|site| {
                site.remove("content/notes/post-4.md");
                site.write("content/posts/post-4.md", &listed_post(4, "one"))
            }),
        ],
    );
    // A post's writing, its title and its tags, and a post added or
    // removed, show where the post is listed, not on every page.
    for at in [1, 2, 3, 5, 6, 7] {
        assert!(
            built[at].0 > 0 && built[at].0 * 2 < built[at].1,
            "{at}: {built:?}"
        );
    }
}

#[test]
fn the_menu_folders_feed_and_languages() {
    let site = Site::listing("menu");
    let settings = site.read("statac.yaml");
    let tags = site.read("content/tags.md");
    let home = site.read("content/index.md");
    let menu = |more: &str| tags.replace("layout: tags\n", &format!("layout: tags\n{more}"));
    let more = |handed: &str| format!("---\ntitle: More\n{handed}---\n");
    through(
        &site,
        &[
            ("a page put in the menu", &|site| {
                site.write("content/tags.md", &menu("menu: true\n"))
            }),
            ("the page made a draft", &|site| {
                site.write("content/tags.md", &menu("menu: true\ndraft: true\n"))
            }),
            ("the draft published", &|site| {
                site.write("content/tags.md", &menu("menu: true\n"))
            }),
            ("the page's menu turned off", &|site| {
                site.write("content/tags.md", &menu("menu: false\n"))
            }),
            ("and on again", &|site| {
                site.write("content/tags.md", &menu("menu: true\n"))
            }),
            ("the page taken out of the menu", &|site| {
                site.write("content/tags.md", &tags)
            }),
            ("a folder added", &|site| {
                site.write("content/more/index.md", &more(""));
                let text = post("Page 1", "2026-02-01", "one", "Page 1 says this.");
                site.write("content/more/page-1.md", &text)
            }),
            ("the folder handing its pages into the menu", &|site| {
                site.write("content/more/index.md", &more("pages.menu: true\n"))
            }),
            ("the folder handing them out of it", &|site| {
                site.write("content/more/index.md", &more("pages.menu: false\n"))
            }),
            ("the folder's title changed", &|site| {
                site.write("content/more/index.md", "---\ntitle: Less\n---\n")
            }),
            ("the folder renamed", &|site| {
                let content = site.root().join("content");
                fs::rename(content.join("more"), content.join("extra")).unwrap()
            }),
            ("the folder moved before the others", &|site| {
                let text = "---\ntitle: Less\npermalink: /a/\n---\n";
                site.write("content/extra/index.md", text)
            }),
            ("the folder removed", &|site| {
                fs::remove_dir_all(site.root().join("content/extra")).unwrap()
            }),
            ("a folder in German", &|site| {
                site.write("content/de/more/index.md", &more(""));
                let text = post("Seite 1", "2026-02-01", "eins", "Seite 1 sagt das.");
                site.write("content/de/more/page-1.md", &text)
            }),
            ("the German folder removed", &|site| {
                fs::remove_dir_all(site.root().join("content/de/more")).unwrap()
            }),
            ("a page", &|site| {
                site.write("content/page-1.md", "---\ntitle: Page 1\n---\nA page.\n")
            }),
            ("the page removed", &|site| site.remove("content/page-1.md")),
            ("the home's title changed", &|site| {
                site.write(
                    "content/index.md",
                    &home.replace("title: Home\n", "title: Welcome\n"),
                )
            }),
            ("the home's feed moved", &|site| {
                site.write(
                    "content/index.md",
                    &home.replace("title: Home\n", "title: Home\nfeed: news.xml\n"),
                )
            }),
            ("the home as it was", &|site| {
                site.write("content/index.md", &home)
            }),
            ("the feed turned off", &|site| {
                site.write("statac.yaml", &format!("{settings}pages.feed: false\n"))
            }),
            ("the feed turned on", &|site| {
                site.write("statac.yaml", &settings)
            }),
            ("the tags page's layout another", &|site| {
                site.write(
                    "content/tags.md",
                    &tags.replace("layout: tags", "layout: page"),
                )
            }),
            ("and the tags page's again", &|site| {
                site.write("content/tags.md", &tags)
            }),
            ("a German page of the tags", &|site| {
                let text = "---\ntitle: Schlagworte\nlayout: tags\n---\n";
                site.write("content/de/tags.md", text)
            }),
            ("the German page's layout another", &|site| {
                let text = "---\ntitle: Schlagworte\nlayout: page\n---\n";
                site.write("content/de/tags.md", text)
            }),
            ("the German page removed", &|site| {
                site.remove("content/de/tags.md")
            }),
            ("the tags page removed", &|site| {
                site.remove("content/tags.md")
            }),
            ("the tags page put back", &|site| {
                site.write("content/tags.md", &tags)
            }),
            ("a translation", &|site| {
                let text = "---\ntitle: Seite\nmenu: true\n---\nDie Seite.\n";
                site.write("content/de/about.md", text)
            }),
            ("the translation removed", &|site| {
                site.remove("content/de/about.md")
            }),
        ],
    );
}

#[test]
fn a_lists_several_feeds_follow_their_names_and_templates() {
    let site = Site::listing("several-feeds");
    let settings = site.read("statac.yaml");
    let home = site.read("content/index.md");
    // The home page and the folders' pages show the site's feeds and
    // their list's.
    let shown = "{{ site.feeds | join(\" \") }}|{{ page.list.feeds | join(\" \") }}\n";
    for (template, rest) in &LISTED[..2] {
        site.write(
            &format!("templates/{template}.html"),
            &format!("{LISTED_BASE}{shown}{rest}"),
        );
    }
    let fed = |feed: &str| home.replace("title: Home\n", &format!("title: Home\nfeed: {feed}\n"));
    through(
        &site,
        &[
            ("the home's feeds made two", &|site| {
                site.write("content/index.md", &fed("[feed.xml, news.xml]"))
            }),
            ("the second given a template of its own", &|site| {
                site.write(
                    "templates/news.xml",
                    "<rss>{{ feed }} {{ list.feed }}{% for post in posts %}\
                     <item>{{ feed_id(post) }}</item>{% endfor %}</rss>\n",
                )
            }),
            ("the two swapped", &|site| {
                site.write("content/index.md", &fed("[news.xml, feed.xml]"))
            }),
            ("the first named again", &|site| {
                site.write("content/index.md", &fed("[news.xml, feed.xml, news.xml]"))
            }),
            ("the second's template removed", &|site| {
                site.remove("templates/news.xml")
            }),
            ("two handed to every list page", &|site| {
                let handed = format!("{settings}pages.feed: [feed.xml, rss.xml]\n");
                site.write("statac.yaml", &handed)
            }),
            ("and taken back", &|site| {
                site.write("statac.yaml", &settings)
            }),
            ("the home as it was", &|site| {
                site.write("content/index.md", &home)
            }),
        ],
    );
}

#[test]
fn what_a_template_shows_of_a_folder_a_feed_and_a_home_follows_them() {
    let Some(_counted) = counted(what_a_template_shows_of_a_folder_a_feed_and_a_home_follows_them)
    else {
        return;
    };
    let site = Site::empty("lists-shown");
    site.write(
        "statac.yaml",
        "title: Site\nlanguage: [en, de]\nurl: https://example.org\nfeed_key: key\ntimezone: UTC\n",
    );
    // Each page shows its folder, the folders of its language, the site's
    // feed and whether the German pages have a home; a page in a folder
    // inside another shows only whether its folder has a page, and its
    // order.
    let shown = "{{ page.folder }} {{ page.folder.title }} {{ page.folder.url }} \
                 [{{ page.folder.feed }}]\n\
                 {% for folder in site.folders %}{{ folder.name }};{% endfor %}\n\
                 [{{ site.feed }}] {{ site.languages['de'] is defined }}\n";
    for template in ["home", "folder", "page"] {
        site.write(&format!("templates/{template}.html"), shown);
    }
    site.write(
        "templates/inner.html",
        "{{ page.folder.page is defined }} {{ page.folder.order }}\n",
    );
    site.write("templates/feed.xml", FEED);
    site.write("content/index.md", "---\ntitle: Home\n---\n");
    site.write("content/a/index.md", "---\ntitle: A\n---\n");
    site.write("content/a/page-1.md", "---\ntitle: Page 1\n---\nA page.\n");
    let inner = "---\ntitle: Page 2\nlayout: inner\n---\nA page.\n";
    site.write("content/a/b/page-2.md", inner);
    site.write("content/c/index.md", "---\ntitle: C\n---\n");
    site.write("content/c/page-3.md", "---\ntitle: Page 3\n---\nA page.\n");
    let folder = |more: &str| format!("---\ntitle: B\n{more}---\n");
    through(
        &site,
        &[
            ("a dated post, which gives the folder a feed", &|site| {
                let text = post("Post 1", "2026-01-01", "one", "Post 1 says this.");
                site.write("content/a/post-1.md", &text)
            }),
            ("a page for the folder inside it", &|site| {
                site.write("content/a/b/index.md", &folder(""))
            }),
            ("that folder's order turned", &|site| {
                site.write("content/a/b/index.md", &folder("order: oldest first\n"))
            }),
            ("a folder moved before the others", &|site| {
                site.write("content/c/index.md", "---\ntitle: C\npermalink: /0/\n---\n")
            }),
            ("a German page", &|site| {
                site.write(
                    "content/de/page-3.md",
                    "---\ntitle: Seite 3\n---\nEine Seite.\n",
                )
            }),
            ("the German home publishing no page", &|site| {
                site.write("content/de/index.md", "---\nindex_page: false\n---\n")
            }),
            ("the German home publishing one", &|site| {
                site.remove("content/de/index.md")
            }),
            ("the German pages removed", &|site| {
                site.remove("content/de/page-3.md")
            }),
            ("the dated post removed", &|site| {
                site.remove("content/a/post-1.md")
            }),
        ],
    );
}

/// Each thing that asks for a list page or for pagination, added and
/// taken away while serving, on a site in one language and in two: the
/// pages a round makes are those a build makes.
#[test]
fn the_list_pages_and_pagination_follow_what_asks_for_them() {
    for (name, languages) in [("asked-one", "en"), ("asked-two", "[en, de]")] {
        let site = Site::empty(name);
        let settings = format!("title: Site\nlanguage: {languages}\ntimezone: UTC\n");
        site.write("statac.yaml", &settings);
        let listed = "{% for folder in site.folders %}{{ folder.url }};{% endfor %}|\
                      {% for tag in site.tags %}{{ tag.url | default('none') }};{% endfor %}|\
                      {{ page.folder.url | default('none') }}\n";
        let list = "{% for post in page.posts %}{{ post.title }};{% endfor %}|\
                    {% if page.next %}{{ page.next.url }}{% endif %}\n";
        site.write("templates/page.html", listed);
        site.write("templates/folder.html", list);
        let tops: &[&str] = match languages {
            "en" => &[""],
            _ => &["", "de/"],
        };
        for top in tops {
            for n in 1..=2 {
                let text = post(
                    &format!("Post {n}"),
                    &format!("2026-01-0{n}"),
                    "one",
                    "Text.",
                );
                let text = text.replacen("---\n", "---\nseries: Series 1\n", 1);
                site.write(&format!("content/{top}notes/post-{n}.md"), &text);
            }
        }
        let with = |more: &str| format!("{settings}{more}");
        through(
            &site,
            &[
                ("`templates/home.html` added", &|site| {
                    site.write("templates/home.html", list)
                }),
                ("a page asked for each tag", &|site| {
                    site.write("statac.yaml", &with("tags.pages: true\n"))
                }),
                ("and for each series", &|site| {
                    site.write(
                        "statac.yaml",
                        &with("tags.pages: true\nseries.pages: true\n"),
                    )
                }),
                ("every list paginated", &|site| {
                    site.write(
                        "statac.yaml",
                        &with("tags.pages: true\nseries.pages: true\nposts_per_page: 1\n"),
                    )
                }),
                ("the folders' pages added", &|site| {
                    for top in tops {
                        site.write(&format!("content/{top}notes/index.md"), "# Notes\n")
                    }
                }),
                ("only the folders' pages paginated", &|site| {
                    site.write(
                        "statac.yaml",
                        &with("tags.pages: true\nseries.pages: true\n"),
                    );
                    for top in tops {
                        site.write(
                            &format!("content/{top}notes/index.md"),
                            "---\nposts_per_page: 1\n---\n# Notes\n",
                        )
                    }
                }),
                ("the home pages written", &|site| {
                    for top in tops {
                        site.write(&format!("content/{top}index.md"), "# Home\n")
                    }
                }),
                ("`templates/home.html` removed", &|site| {
                    site.remove("templates/home.html")
                }),
                ("the home pages removed", &|site| {
                    for top in tops {
                        site.remove(&format!("content/{top}index.md"))
                    }
                }),
                ("the folders' pages removed", &|site| {
                    for top in tops {
                        site.remove(&format!("content/{top}notes/index.md"))
                    }
                }),
                ("the settings as they were", &|site| {
                    site.write("statac.yaml", &settings)
                }),
            ],
        );
    }
}

#[test]
fn a_tag_or_a_series_found_by_a_spelling_follows_the_spellings_there_are() {
    let Some(_counted) =
        counted(a_tag_or_a_series_found_by_a_spelling_follows_the_spellings_there_are)
    else {
        return;
    };
    let site = Site::new("spellings");
    let found = "[{{ site.tags['Cafe'] is defined }} {{ 'Cafe' in site.tags }} \
                 {{ page.tags['Cafe'] is defined }} {{ site.series['Cafe'] is defined }}]\n";
    // Nothing else on any page, so only the lookups can build it again.
    for template in ["home", "folder", "page"] {
        site.write(&format!("templates/{template}.html"), found);
    }
    let spelt = |n: u32, spelling: &str| {
        let text = format!("Post {n} says this.");
        let date = format!("2026-01-0{n}");
        let tags = format!("one, {spelling}");
        let written = post(&format!("Post {n}"), &date, &tags, &text);
        written.replacen("---\n", &format!("---\nseries: {spelling}\n"), 1)
    };
    through(
        &site,
        &[
            // Shown as most of their posts spell them, throughout.
            ("a tag and a series", &|site| {
                site.write("content/post-1.md", &spelt(1, "Café"));
                site.write("content/post-3.md", &spelt(3, "Café"))
            }),
            ("a post spelling them another way", &|site| {
                site.write("content/post-2.md", &spelt(2, "Cafe"))
            }),
            ("the post spelling them as the others do", &|site| {
                site.write("content/post-2.md", &spelt(2, "Café"))
            }),
            ("and the other way again", &|site| {
                site.write("content/post-2.md", &spelt(2, "Cafe"))
            }),
        ],
    );
}

#[test]
fn a_folders_pager_follows_whether_its_page_is_published() {
    let site = Site::new("pager");
    let shown = "{{ page.folder.pager | length }}\n";
    for template in ["home", "folder", "page"] {
        site.write(&format!("templates/{template}.html"), shown);
    }
    let folder = |more: &str| format!("---\ntitle: Notes\n{more}---\n");
    site.write("content/notes/index.md", &folder(""));
    site.write(
        "content/notes/note-1.md",
        "---\ntitle: Note 1\n---\nA note.\n",
    );
    through(
        &site,
        &[
            ("the folder's page publishing nothing", &|site| {
                site.write("content/notes/index.md", &folder("index_page: false\n"))
            }),
            ("published again", &|site| {
                site.write("content/notes/index.md", &folder(""))
            }),
        ],
    );
}
