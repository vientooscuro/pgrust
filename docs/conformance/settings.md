# Settings that answer differently from PostgreSQL 19

- `escape_string_warning`: PostgreSQL 19 removed it and answers `SET escape_string_warning = off` with
  "unrecognized configuration parameter". It is still accepted here: old dumps and clients set it, and refusing it helps
  nobody. `standard_conforming_strings` follows PostgreSQL 19: it can only be `on`.
