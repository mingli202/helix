# Personal helix fork

Helix is great editor and I really like it, but there are a few things that it doesn't have that I
wish it had. This is helix with features that I want but the team might not. It includes:

- Another way reading diagnostics: diagnostics are shown in a hover popup rather than the built-in
  inline diagnostics. The maintainer said they didn't want other ways of displaying diagnostics
  [link](https://github.com/helix-editor/helix/issues/10498#issuecomment-2061867558).
  <img src="./diagnostics-hover.png" alt="Diagnostics hover" witdh="100%">
- Treesitter context like [nvim-treesitter-context](https://github.com/nvim-treesitter/nvim-treesitter-context)
  <img src="./context-header-lines.png" alt="Context header" witdh="100%">
- Keymaps for create/deleting/renaming files and moving around in the explorer picker (finally the
  explorer is usable). It's still in discussion how we would want to allow for custom remaps in the
  config file since it's not a scriptable language [#5505](https://github.com/helix-editor/helix/issues/5505).
- Better ASM treesitter highlighting.
- Added tsc language server so I can use it intead of tsserver.
- TODO: linter support.
- TODO: popups that is a normal buffer so I can have my keymaps on it.

## Install

My fork is being installed automatically through home manager in my [.dotfiles](https://github.com/mingli202/.dotfiles/blob/main/home-manager/home.nix)
repo. It does

Clones the repo to ~/dev/helix-fork if it doesn't exist
```sh
git clone https://github.com/mingli202/helix --branch personal "$repo"
```

Then installs it with cargo
```sh
GIT_CONFIG_GLOBAL="/dev/null" HELIX_DEFAULT_RUNTIME="$repo/runtime" cargo install --path helix-term --locked
```

## Notes

my-helix-fork is a copy of my personal branch on my helix fork. To update the copy, run
```sh
# add remote in the helix fork repo containing the personal branch
git remote add helix-copy git@github.com:mingli202/my-helix-fork.git

# push the personal branch to the copy repo
git push --force-with-lease helix-copy personal:main
```
