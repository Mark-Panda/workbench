;; Minimal WASI Preview 1 example: with input exactly the JSON number 1,
;; print true; for the JSON number 2, print false.
(module
  (import "wasi_snapshot_preview1" "fd_read"
    (func $read (param i32 i32 i32 i32) (result i32)))
  (import "wasi_snapshot_preview1" "fd_write"
    (func $write (param i32 i32 i32 i32) (result i32)))
  (memory (export "memory") 1)
  (data (i32.const 16) "true")
  (data (i32.const 24) "false")
  (func (export "_start")
    (i32.store (i32.const 0) (i32.const 64))
    (i32.store (i32.const 4) (i32.const 2))
    (drop (call $read (i32.const 0) (i32.const 0) (i32.const 1) (i32.const 8)))
    (if (i32.and
          (i32.eq (i32.load (i32.const 8)) (i32.const 1))
          (i32.eq (i32.load8_u (i32.const 64)) (i32.const 49)))
      (then
        (i32.store (i32.const 0) (i32.const 16))
        (i32.store (i32.const 4) (i32.const 4)))
      (else
        (i32.store (i32.const 0) (i32.const 24))
        (i32.store (i32.const 4) (i32.const 5))))
    (drop (call $write (i32.const 1) (i32.const 0) (i32.const 1) (i32.const 8)))))
