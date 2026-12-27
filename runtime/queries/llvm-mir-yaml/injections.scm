; inherits: yaml

((document (block_node (block_scalar) @injection.content))
 (#set! injection.language "llvm"))

; BUG: there is no language named mir, so this does nothing. It is called llvm-mir. See
; docs/assumptions/syntax.md
((document (block_node (block_mapping (block_mapping_pair
  key: (flow_node (plain_scalar (string_scalar))) ; "body"
  value: (block_node (block_scalar) @injection.content)))))
  (#set! injection.language "mir"))
