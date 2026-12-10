//! Cell decorations that don't fit in the 16-byte cell: RGB underline colors
//! (SGR 58) and hyperlinks (OSC 8).
//!
//! `Cell::ul` holds one `u16`:
//! - `0`: nothing (underline in the text color, no link)
//! - `1..=256`: a palette underline color and no link (no table lookup)
//! - `257..`: an entry of the shared [`Decos`] table (an RGB underline color,
//!   a link, or both)
//!
//! The table only grows while the program writes; when it fills up it is
//! compacted to the entries still referenced by a cell or a saved pen.

use std::collections::HashMap;

use crate::cell::Color;

const FIRST_ENTRY: usize = 257;

/// A hyperlink target (OSC 8).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Hyperlink {
    pub uri: String,
    /// The `id=` parameter: cells with the same id and URI are one link even
    /// when they are not next to each other.
    pub id: Option<String>,
}

/// One decoration entry: an underline color (`Default` = text color) and a
/// link (`0` = none, else index + 1 into the link table).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Deco {
    pub ul: Color,
    pub link: u32,
}

/// Called on each `Cell::ul` / held link number during [`Decos::compact`].
pub(crate) type UlVisitor<'a> = &'a mut dyn FnMut(&mut u16);
pub(crate) type LinkVisitor<'a> = &'a mut dyn FnMut(&mut u32);

#[derive(Clone, Debug)]
pub(crate) struct Decos {
    table: Vec<Deco>,
    ids: HashMap<Deco, u16>,
    links: Vec<Hyperlink>,
    link_ids: HashMap<Hyperlink, u32>,
    /// Table sizes at which to compact (lowered in tests).
    max_entries: usize,
    max_links: usize,
}

impl Default for Decos {
    fn default() -> Self {
        Self {
            table: Vec::new(),
            ids: HashMap::new(),
            links: Vec::new(),
            link_ids: HashMap::new(),
            max_entries: u16::MAX as usize + 1 - FIRST_ENTRY,
            max_links: 1 << 16,
        }
    }
}

impl Decos {
    pub(crate) fn save(&self, w: &mut crate::snapshot::W) {
        w.usize(self.table.len());
        for d in &self.table {
            w.color(d.ul);
            w.u32(d.link);
        }
        w.usize(self.links.len());
        for l in &self.links {
            w.str(&l.uri);
            w.opt_str(l.id.as_deref());
        }
        w.usize(self.max_entries);
        w.usize(self.max_links);
    }

    /// The lookup maps are rebuilt from the tables.
    pub(crate) fn load(r: &mut crate::snapshot::R) -> Option<Self> {
        let n = r.len(5)?;
        let mut table = Vec::with_capacity(n);
        for _ in 0..n {
            table.push(Deco {
                ul: r.color()?,
                link: r.u32()?,
            });
        }
        let n = r.len(9)?;
        let mut links = Vec::with_capacity(n);
        for _ in 0..n {
            links.push(Hyperlink {
                uri: r.string()?,
                id: r.opt_string()?,
            });
        }
        let ids = table
            .iter()
            .enumerate()
            .map(|(i, d)| (*d, (i + FIRST_ENTRY) as u16))
            .collect();
        let link_ids = links
            .iter()
            .enumerate()
            .map(|(i, l)| (l.clone(), i as u32 + 1))
            .collect();
        Some(Self {
            table,
            ids,
            links,
            link_ids,
            max_entries: r.usize()?,
            max_links: r.usize()?,
        })
    }

    #[cfg(test)]
    pub(crate) fn with_limits(max_entries: usize, max_links: usize) -> Self {
        Self {
            max_entries,
            max_links,
            ..Self::default()
        }
    }

    /// The decoration of a `Cell::ul` value.
    pub(crate) fn get(&self, v: u16) -> Deco {
        match v {
            0 => Deco {
                ul: Color::Default,
                link: 0,
            },
            n @ 1..=256 => Deco {
                ul: Color::Indexed((n - 1) as u8),
                link: 0,
            },
            n => self
                .table
                .get(n as usize - FIRST_ENTRY)
                .copied()
                .unwrap_or(Deco {
                    ul: Color::Default,
                    link: 0,
                }),
        }
    }

    pub(crate) fn link(&self, link: u32) -> Option<&Hyperlink> {
        self.links.get((link as usize).checked_sub(1)?)
    }

    /// The `Cell::ul` value for `deco`, or `None` when the table is full
    /// (compact and retry).
    pub(crate) fn encode(&mut self, deco: Deco) -> Option<u16> {
        match deco {
            Deco {
                ul: Color::Default,
                link: 0,
            } => return Some(0),
            Deco {
                ul: Color::Indexed(i),
                link: 0,
            } => return Some(i as u16 + 1),
            _ => {}
        }
        if let Some(&id) = self.ids.get(&deco) {
            return Some(id);
        }
        if self.table.len() >= self.max_entries {
            return None;
        }
        let id = (self.table.len() + FIRST_ENTRY) as u16;
        self.table.push(deco);
        self.ids.insert(deco, id);
        Some(id)
    }

    /// The link number for `link`, or `None` when the table is full.
    pub(crate) fn intern_link(&mut self, link: Hyperlink) -> Option<u32> {
        if let Some(&n) = self.link_ids.get(&link) {
            return Some(n);
        }
        if self.links.len() >= self.max_links {
            return None;
        }
        self.links.push(link.clone());
        let n = self.links.len() as u32;
        self.link_ids.insert(link, n);
        Some(n)
    }

    /// Drop the entries nobody references. `visit` must call its first
    /// argument on every `Cell::ul` in use (cells and saved pens) and its
    /// second on every link number held outside cells (pens). It is called
    /// twice: once to mark, once to rewrite.
    pub(crate) fn compact(&mut self, visit: &mut dyn FnMut(UlVisitor, LinkVisitor)) {
        let mut used = vec![false; self.table.len()];
        let mut used_links = vec![false; self.links.len()];
        fn mark_link(used_links: &mut [bool], n: u32) {
            if let Some(u) = (n as usize)
                .checked_sub(1)
                .and_then(|i| used_links.get_mut(i))
            {
                *u = true;
            }
        }
        visit(
            &mut |v| {
                if let Some(u) = (*v as usize)
                    .checked_sub(FIRST_ENTRY)
                    .and_then(|i| used.get_mut(i))
                {
                    *u = true;
                }
            },
            &mut |n| mark_link(&mut used_links, *n),
        );
        for (deco, &u) in self.table.iter().zip(&used) {
            if u {
                mark_link(&mut used_links, deco.link);
            }
        }

        let mut link_map = vec![0u32; self.links.len() + 1];
        let old_links = std::mem::take(&mut self.links);
        self.link_ids.clear();
        for (i, link) in old_links.into_iter().enumerate() {
            if used_links[i] {
                self.links.push(link.clone());
                let n = self.links.len() as u32;
                self.link_ids.insert(link, n);
                link_map[i + 1] = n;
            }
        }

        let mut map = vec![0u16; self.table.len()];
        let old = std::mem::take(&mut self.table);
        self.ids.clear();
        for (i, mut deco) in old.into_iter().enumerate() {
            if used[i] {
                deco.link = link_map[deco.link as usize];
                let id = (self.table.len() + FIRST_ENTRY) as u16;
                self.table.push(deco);
                self.ids.insert(deco, id);
                map[i] = id;
            }
        }
        visit(
            &mut |v| {
                if let Some(slot) = (*v as usize).checked_sub(FIRST_ENTRY) {
                    *v = map.get(slot).copied().unwrap_or(0);
                }
            },
            &mut |n| *n = link_map.get(*n as usize).copied().unwrap_or(0),
        );
    }
}
