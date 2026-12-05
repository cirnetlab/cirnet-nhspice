# Upstream source and licensing

NHSPICE is a CIRNETLAB downstream of ngspice. This import preserves the SPICE3f5 analog engine, XSPICE event and mixed-signal extensions, CIDER numerical device simulation, and optional OSDI sources. These are source inventory statements. Enabled features and runtime support require separate build and execution evidence.

## Source identity

| Item | Value |
| --- | --- |
| Upstream Git repository | https://git.code.sf.net/p/ngspice/ngspice |
| Local branch at import | `pre-master-48` |
| Upstream commit | `6af3a7d083c05428d07f38c1b2e0174b295c208f` |
| Upstream tree | `3d90a3aca75ee0900d589e1c04f08850587e8bfc` |
| NHSPICE parent baseline | `2d41e0171b1c14a5d6ec5767d0a2333712ce9863` |
| Upstream paths | 4,647 regular blobs, 44 of which have the executable mode. No Git submodules or symbolic links. |

The import used `git -c core.autocrlf=false -c core.eol=lf archive --format=tar` on the pinned commit in the local SourceForge checkout. The archive was checked against `git ls-tree -r -z` and copied to the repository root. Each destination file was checked against the Git blob digest in [UPSTREAM-MANIFEST.tsv](UPSTREAM-MANIFEST.tsv). The manifest also preserves source Git modes for staging on Windows. No paths collided. The import preserves upstream root `README`, the existing NHSPICE `README.md` text, both sets of license notices, and the existing NHSPICE commit history. The original upstream history remains in the source checkout identified above.

## License inventory

[COPYING](COPYING) and file-level notices govern the imported source. The upstream summary identifies Modified BSD as its default and records exceptions. Check the local file notices wherever an individual component supplies its own terms.

| Component | Notices in this tree |
| --- | --- |
| Main engine, CIDER, examples and tests | Modified BSD upstream default, subject to component and model terms |
| Build macros | Individual notices under `m4/` |
| Sparse 1.3 | MIT-style notice in `src/maths/sparse/` |
| Bundled SuiteSparse | KLU and BTF LGPL 2.1 or later, AMD and COLAMD BSD 3-Clause, plus file-level SuiteSparse configuration notices |
| XSPICE and NDEV | Public domain notices. The XSPICE table code model is GPL version 2 or later. |
| Tcl entry point and numparam | LGPL notices in [COPYING](COPYING) and the corresponding source |
| OSDI | MPL 2.0 for the upstream loader, with separate terms for model examples |
| Licensing document | CC BY-SA 4.0 for [COPYING](COPYING) itself |

Several tracked model resources require distribution review. `examples/p-to-n-examples/MCP6041.txt` contains a Microchip product-use restriction. `examples/rf/hb/amp2n2222/2N2222A.txt` identifies proprietary material and refers to Symmetry's separate agreement. `examples/osdi/EKV2.6/ekv26_mod.va` includes both restriction language and an ECL 2.0 notice. The Texas Instruments model files, including `examples/optran/models/OPA1611.LIB` and `examples/p-to-n-examples/TLC555.LIB`, require verification of the applicable model terms. The resource inventory includes duplicates in example trees and must be checked by path before distribution.

This local import retains the original model files and their notices. Distribution of the complete tree requires documented clearance for restricted or ambiguous resources. Binary distribution also requires a linked component and code-model inventory and fulfillment of the applicable notice and source obligations. See [LICENSING.md](LICENSING.md) for the existing CIRNETLAB review requirements.
