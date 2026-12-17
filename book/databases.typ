#import "template/isss.typ": *

#show: book.with(
  title: "Append Only",
  display-title: [Append\ Only],
  subtitle: [Easing into databases one step at a time~— from a single log file and a hash map to sorted keys, tables and indices, built in Rust on yabiir.],
  author: "Javier Fernandez",
  credit: "JAVIER FERNANDEZ, EDITOR",
  edition: "Incipient draft · 2026",
  band: "Logs · Indices · Tables · Rust",
)

#set page(numbering: "i")
#counter(page).update(1)
#bookmark[Contents]
#toc()

#set page(numbering: "1")
#counter(page).update(1)

// ── Part I — Finding Things ─────────────────────────────────────────────
#part("Finding Things", label: <part-finding>, blurb: [What `SELECT *` needs from a store, what an index is, what a hash index can and cannot answer, what keeping keys in order buys, and why a secondary index is one more table.])
#include "chapters/00-select-star.typ"
#include "chapters/01-selection-by-key.typ"
#include "chapters/02-sorted-indexes.typ"
#include "chapters/03-sql-to-get-and-scan.typ"
#include "chapters/04-attributes.typ"
#include "chapters/05-delete.typ"
#include "chapters/06-update.typ"
#include "chapters/07-tables.typ"
#include "chapters/08-secondary-indexes.typ"
#include "chapters/09-insert-select.typ"
#include "chapters/10-product.typ"
#include "chapters/11-join.typ"
#include "chapters/12-foreign-keys.typ"
#include "chapters/13-division.typ"
#include "chapters/14-semi-joins.typ"
#include "chapters/15-calculus.typ"

#appendices[
#include "chapters/A-bags-and-nulls.typ"
#include "chapters/B-typed-tables.typ"
]

#group-start[Bibliography]
#show bibliography: set heading(bookmarked: false)
#bibliography("refs.bib", title: "Bibliography", style: "ieee")
