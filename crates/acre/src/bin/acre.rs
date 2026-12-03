//! The `acre` binary: the vanilla client. Everything it does is `acre::entry::main_with` with
//! nothing attached (item EXT1b); the acre-plus binary calls the same entry with its host.

fn main() {
    acre::entry::main_with(acre::ext::no_extensions());
}
