#ifndef LUNARIA_FFI_H
#define LUNARIA_FFI_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/* Status codes returned by C ABI functions. */
#define LUNARIA_OK 0
#define LUNARIA_ERR_INVALID_ARG (-1)
#define LUNARIA_ERR_LAYOUT (-2)

/* DisplayMode discriminants for LunariaUiStyle.display */
#define LUNARIA_DISPLAY_FLEX 0
#define LUNARIA_DISPLAY_BLOCK 1
#define LUNARIA_DISPLAY_GRID 2
#define LUNARIA_DISPLAY_NONE 3

/* PositionMode discriminants for LunariaUiStyle.position */
#define LUNARIA_POSITION_RELATIVE 0
#define LUNARIA_POSITION_ABSOLUTE 1

/* FlexDirection discriminants for LunariaUiStyle.flex_dir */
#define LUNARIA_FLEX_ROW 0
#define LUNARIA_FLEX_COLUMN 1
#define LUNARIA_FLEX_ROW_REVERSE 2
#define LUNARIA_FLEX_COLUMN_REVERSE 3

/* AlignItems discriminants for LunariaUiStyle.align_items */
#define LUNARIA_ALIGN_AUTO 0
#define LUNARIA_ALIGN_START 1
#define LUNARIA_ALIGN_END 2
#define LUNARIA_ALIGN_CENTER 3
#define LUNARIA_ALIGN_STRETCH 4
#define LUNARIA_ALIGN_BASELINE 5

/* JustifyContent discriminants for LunariaUiStyle.justify_content */
#define LUNARIA_JUSTIFY_AUTO 0
#define LUNARIA_JUSTIFY_START 1
#define LUNARIA_JUSTIFY_END 2
#define LUNARIA_JUSTIFY_CENTER 3
#define LUNARIA_JUSTIFY_SPACE_BETWEEN 4
#define LUNARIA_JUSTIFY_SPACE_AROUND 5
#define LUNARIA_JUSTIFY_SPACE_EVENLY 6

/* FlexWrap discriminants for LunariaUiStyle.flex_wrap */
#define LUNARIA_WRAP_NONE 0
#define LUNARIA_WRAP_WRAP 1
#define LUNARIA_WRAP_WRAP_REVERSE 2

/* Opaque handle to a Rust-owned FrameArena. */
typedef struct LunariaArena LunariaArena;

/* Strict 64-byte POD UI style struct.
 * Negative or NaN values in `size` or `min_size` mean `auto`.
 * `padding` and `margin` are ordered [left, right, top, bottom].
 */
typedef struct LunariaUiStyle {
    uint8_t display;
    uint8_t position;
    uint8_t flex_dir;
    uint8_t align_items;
    uint8_t justify_content;
    uint8_t flex_wrap;
    uint8_t _pad0[2];
    float size[2];
    float min_size[2];
    float padding[4];
    float margin[4];
    float gap[2];
} LunariaUiStyle;

/* 16-byte computed layout rectangle. */
typedef struct LunariaLayoutRect {
    float x;
    float y;
    float width;
    float height;
} LunariaLayoutRect;

#if defined(__STDC_VERSION__) && __STDC_VERSION__ >= 201112L
_Static_assert(sizeof(LunariaUiStyle) == 64, "LunariaUiStyle must be 64 bytes");
_Static_assert(sizeof(LunariaLayoutRect) == 16, "LunariaLayoutRect must be 16 bytes");
#elif defined(__cplusplus) && __cplusplus >= 201103L
static_assert(sizeof(LunariaUiStyle) == 64, "LunariaUiStyle must be 64 bytes");
static_assert(sizeof(LunariaLayoutRect) == 16, "LunariaLayoutRect must be 16 bytes");
#endif

/* FrameArena lifecycle and allocation API. */
LunariaArena *lunaria_arena_create(size_t capacity);
void lunaria_arena_destroy(LunariaArena *arena);
void lunaria_arena_reset(LunariaArena *arena);
size_t lunaria_arena_used_len(const LunariaArena *arena);
size_t lunaria_arena_capacity(const LunariaArena *arena);

/* Allocates a zero-initialized slice of `count` elements in `arena`.
 * Returns NULL on invalid arguments, overflow, or out-of-memory.
 */
uint8_t *lunaria_alloc_slice(
    LunariaArena *arena,
    size_t elem_size,
    size_t elem_align,
    size_t count
);

/* Computes UI layout for `node_count` nodes.
 * `parents[i] == -1` designates the root node.
 * Returns LUNARIA_OK (0) on success, or a negative error code on failure.
 */
int32_t lunaria_compute_ui_layout(
    const LunariaUiStyle *styles,
    const int32_t *parents,
    size_t node_count,
    float viewport_width,
    float viewport_height,
    LunariaLayoutRect *out_rects
);

#ifdef __cplusplus
}
#endif

#endif /* LUNARIA_FFI_H */
