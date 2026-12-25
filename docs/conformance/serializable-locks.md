# Predicate locks of a serializable read

A serializable read leaves SIREAD locks, and a writer of what they cover is a
conflict (`src/backend/storage/lmgr/predicate.c`). The locks must cover whatever
the rows a statement returned depend on. Which locks do that is not a surface:
finer or later locks than PostgreSQL's are allowed while they still cover it,
and coarser ones cost only aborts.

What a client can see is a 40001 PostgreSQL raises and pgrust does not, or the
other way round. An execution neither aborts must be serializable.

## Rule 1: a NULL join key reads no inner table

The point path (`runner/point/lookup`) looks an inner row up by one key. A NULL
key matches nothing, so the inner table is neither read nor locked until a key
that is not NULL. ExecNestLoop scans it, and ExecHash builds from it, all the
same, and lock it. The rows returned are the preserved side's alone, so a writer
of the inner table is no conflict.

## Rule 2: a sorted join locks as it is read

Under a bounded sort the point path sorts the driving table first and looks the
inner rows up as the cursor asks for them. PostgreSQL joins every row before the
first one leaves the sort. A cursor read in part holds the locks of the rows it
returned, and at its end the same as PostgreSQL's.
Checked by `scripts/serializable-cursor.py`.

## Rule 3: an index-only input locks the row

The point path reads the table's row where PostgreSQL skips an all-visible page.
It locks that row; PostgreSQL locks the heap page. Both lock the leaf page of the
index, which is what a key inserted later conflicts with, found or not.

## Coarser than PostgreSQL

The executor opens a nest's constant inner scan (`d.id = 77`) with the statement,
so the table is locked even when the driving side has no row and PostgreSQL never
starts that scan.
