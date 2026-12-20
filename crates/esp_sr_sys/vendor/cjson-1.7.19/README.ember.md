# cJSON provenance

ESP-SR 2.4.6 declares `espressif/cjson ^1.7.19`. This directory contains the
upstream cJSON v1.7.19 source at commit
`c859b25da02955fef659d658b8f324b5cde87be3` plus its MIT license.

For the bare-metal build, the only source adjustment replaces the newlib
`tolower`/`_ctype_` dependency in `case_insensitive_strcmp` with an equivalent
ASCII-only helper. ESP-SR model JSON keys are ASCII. Parsing and data structure
logic are otherwise unchanged.
