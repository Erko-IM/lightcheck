//! What a drawing grows to once it's laid out, found out beforehand.
//!
//! Whatever refers to a mask, a marker or the like gets a copy of its own, and
//! what is in there may refer to more of them, so a few lines can ask for more
//! than any computer has. The parser follows them all the way, however far it
//! is.

use resvg::usvg::roxmltree::{Document, Node};
use simplecss::{AttributeOperator, DeclarationTokenizer, PseudoClass, StyleSheet};
use std::cell::Cell;
use std::collections::HashMap;

/// Bytes an element takes once it's laid out, roughly, besides the text it is
/// written in.
const ELEMENT: f64 = 1000.0;
/// Bytes a drawing may take, ...
const MOST: f64 = 2e9;
/// ... and nanoseconds, for what the parser goes over again and again.
const TIME: f64 = 3e9;
/// Elements asked for their parent, by rules for things within things.
const CLIMBS: u32 = 100_000_000;

/// How much of all that a drawing may take this one does, if there is an end to
/// it: `deep` is how many elements may be within each other or refer to each
/// other.
pub fn share(xml: &Document, deep: u32) -> Option<f64> {
    let nodes = xml.descendants().count();
    let is = |name: &'static str| move |node: &Node| node.tag_name().name() == name;
    let styles = xml.descendants().filter(is("style"));
    let styles: Vec<String> = styles
        .map(|style| style.children().filter_map(|part| part.text()).collect())
        .collect();
    let rules: usize = styles.iter().map(|style| style.matches('{').count()).sum();
    let classes = xml.descendants().filter_map(|node| node.attribute("class"));
    let classes: usize = classes.map(str::len).sum();
    let time = xml.input_text().len() as f64 * 5.0
        + styles.iter().map(|style| parsed(style)).sum::<f64>()
        // Each rule is tried on every element.
        + rules as f64 * (nodes as f64 * 16.0 + classes as f64 * 2.0);
    if time > TIME {
        return None;
    }
    let mut sheet = StyleSheet::new();
    styles.iter().for_each(|style| sheet.parse_more(style));
    // The others can neither make it grow nor take long.
    sheet.rules.retain(|rule| {
        let refers = rule.declarations.iter().any(|d| d.value.contains("url("));
        refers || rule.selector.to_string().matches(' ').count() > 1
    });
    let mut named: HashMap<&str, Vec<Node>> = HashMap::new();
    for node in xml.descendants() {
        if let Some(name) = node.attribute("id") {
            named.entry(name).or_default().push(node);
        }
    }
    let mut growth = Growth {
        named,
        sheet,
        climbs: Cell::new(0),
        known: vec![None; nodes],
        deep,
    };
    // In this order the parser looks for those that lead back to themselves.
    let mut parts = xml.descendants().filter(|node| {
        let name = node.tag_name().name();
        matches!(name, "clipPath" | "filter" | "marker" | "mask" | "pattern")
    });
    if !parts.all(|part| growth.of(part, 0).is_some()) {
        return None;
    }
    let all = growth.of(xml.root(), 0)?;
    let share = (all.bytes / MOST).max((time + all.time) / TIME);
    (share <= 1.0).then_some(share)
}

/// How much of what a drawing may take goes into reading its attributes: the
/// parser looks at all those before each in the same element, and copies the
/// names of all spaces for every element that adds one.
pub fn attributes(text: &str) -> f64 {
    let each = text.split('<').map(|part| part.matches('=').count() as f64);
    let time = each.map(|count| count * count * 1.5).sum::<f64>() / TIME;
    let names = || {
        text.split("xmlns")
            .skip(1)
            .map(|rest| rest.split('=').next())
    };
    let different: std::collections::HashSet<_> = names().collect();
    // Two bytes for each.
    let bytes = 2.0 * different.len() as f64 * names().count() as f64;
    time.max(bytes / MOST)
}

/// Nanoseconds to take apart what a style says: to do so the parser counts the
/// lines up to every part of it.
fn parsed(style: &str) -> f64 {
    style.matches(':').count() as f64 * style.len() as f64 / 3.0
}

#[derive(Clone, Copy, Default)]
struct Grown {
    bytes: f64,
    time: f64,
    /// Things to draw in it, all of which take on what is said about it.
    shapes: f64,
    /// Points of those, each of which may get a marker.
    points: f64,
    /// Elements within each other.
    deep: u32,
}

impl Grown {
    fn add(&mut self, other: Grown, times: f64) {
        self.bytes += other.bytes * times;
        self.time += other.time * times;
        self.deep = self.deep.max(other.deep + 1);
    }

    /// Things that become part of it, not just of how it looks.
    fn hold(&mut self, other: Grown) {
        self.shapes += other.shapes;
        self.points += other.points;
    }
}

struct Growth<'a> {
    named: HashMap<&'a str, Vec<Node<'a, 'a>>>,
    sheet: StyleSheet<'a>,
    climbs: Cell<u32>,
    known: Vec<Option<Grown>>,
    deep: u32,
}

impl<'a> Growth<'a> {
    /// `None` if there is no end to it.
    fn of(&mut self, node: Node<'a, 'a>, above: u32) -> Option<Grown> {
        if above > self.deep || self.climbs.get() > CLIMBS {
            return None;
        }
        let place = node.id().get_usize();
        let all = match self.known[place] {
            Some(known) => known,
            None => {
                // What leads back to itself is left out by the parser too.
                self.known[place] = Some(Grown::default());
                let all = self.sum(node, above)?;
                *self.known[place].insert(all)
            }
        };
        (above + all.deep <= self.deep).then_some(all)
    }

    fn sum(&mut self, node: Node<'a, 'a>, above: u32) -> Option<Grown> {
        let name = node.tag_name().name();
        let style = node.attribute("style").unwrap_or_default();
        let mut all = Grown {
            bytes: ELEMENT,
            time: parsed(style),
            ..Grown::default()
        };
        if all.time > TIME {
            return None;
        }
        let said = self.said(node, style);
        for (what, value) in &said {
            all.bytes += value.len() as f64;
            match *what {
                "d" | "points" => all.points += numbers(value) / 2.0,
                // Something round gets the more curves the larger it is.
                "r" | "rx" | "ry" if length(value) > 1e12 => return None,
                _ => {}
            }
        }
        for child in node.children() {
            if child.is_element() {
                let inside = self.of(child, above + 1)?;
                all.add(inside, 1.0);
                all.hold(inside);
            } else if matches!(name, "text" | "textPath" | "tspan") {
                // Each letter is a shape.
                all.shapes += child.text().unwrap_or_default().len() as f64;
            }
        }
        all.shapes = all.shapes.max(1.0);
        if name == "text" {
            // It's laid out as a whole for each of its parts, and counted from
            // the start for each of its letters.
            let parts = all.bytes / ELEMENT;
            all.time += all.shapes * (all.shapes * 0.8 + parts * 160.0);
        }
        for (what, value) in said {
            let times = match what {
                "fill" | "stroke" | "marker-start" | "marker-end" => all.shapes,
                "marker" | "marker-mid" => all.points,
                // A link to somewhere else.
                "href" if name == "a" => continue,
                _ => 1.0,
            };
            for id in links(what, value) {
                for target in self.named.get(id).cloned().unwrap_or_default() {
                    let it = self.of(target, above + 1)?;
                    all.add(it, times);
                    if what == "href" {
                        all.hold(it);
                        // It's searched for what leads back.
                        all.time += target.range().len() as f64;
                    }
                    if name == "tref" {
                        // Takes in the text, and is found the slow way.
                        all.shapes += target.range().len() as f64;
                        all.time += node.document().input_text().len() as f64;
                    }
                }
            }
        }
        Some(all)
    }

    /// What an element says about itself, and the style sheets about it.
    fn said(&self, node: Node<'a, 'a>, style: &'a str) -> Vec<(&'a str, &'a str)> {
        let own = node.attributes().map(|a| (a.name(), a.value()));
        let mut said: Vec<_> = own.collect();
        if style.contains("url(") {
            said.extend(DeclarationTokenizer::from(style).map(|d| (d.name, d.value)));
        }
        let element = Element {
            node,
            climbs: &self.climbs,
        };
        for rule in &self.sheet.rules {
            if node.is_element() && rule.selector.matches(&element) {
                said.extend(rule.declarations.iter().map(|d| (d.name, d.value)));
            }
        }
        said
    }
}

/// The names of what a value refers to.
fn links<'a>(what: &str, value: &'a str) -> impl Iterator<Item = &'a str> {
    let whole = (what == "href").then(|| value.trim().strip_prefix('#'));
    let parts = value.split("url(").skip(1).filter_map(|rest| {
        let rest = rest.trim_start_matches([' ', '"', '\'']);
        rest.strip_prefix('#')?.split([')', ' ', '"', '\'']).next()
    });
    whole.flatten().into_iter().chain(parts)
}

/// How many numbers there are, one with a fraction being two.
fn numbers(list: &str) -> f64 {
    let runs = list.split(|c: char| !c.is_ascii_digit());
    runs.filter(|run| !run.is_empty()).count() as f64
}

/// A length without its unit.
fn length(value: &str) -> f64 {
    let number = value.trim_end_matches(|c: char| c.is_ascii_alphabetic() || c == '%');
    number.trim().parse().unwrap_or(0.0)
}

/// An element as style sheets look at it, counting how often they go on to
/// the one around it.
struct Element<'a, 'b> {
    node: Node<'a, 'a>,
    climbs: &'b Cell<u32>,
}

impl simplecss::Element for Element<'_, '_> {
    fn parent_element(&self) -> Option<Self> {
        self.climbs.set(self.climbs.get() + 1);
        let node = self.node.parent_element()?;
        (self.climbs.get() <= CLIMBS).then_some(Element { node, ..*self })
    }

    fn prev_sibling_element(&self) -> Option<Self> {
        let node = self.node.prev_sibling_element()?;
        Some(Element { node, ..*self })
    }

    fn has_local_name(&self, name: &str) -> bool {
        self.node.tag_name().name() == name
    }

    fn attribute_matches(&self, name: &str, by: AttributeOperator) -> bool {
        self.node
            .attribute(name)
            .is_some_and(|value| by.matches(value))
    }

    fn pseudo_class_matches(&self, class: PseudoClass) -> bool {
        class == PseudoClass::FirstChild && self.node.prev_sibling_element().is_none()
    }
}
