
// Determine endian and pointer size based on known defines.
// TS_BIG_ENDIAN and TS_PTR_SIZE can be set as -D compiler arguments
// to override this.

#if !defined(TS_BIG_ENDIAN)
#if (defined(__BYTE_ORDER__) && __BYTE_ORDER__ == __ORDER_BIG_ENDIAN__) \
  || (defined( __APPLE_CC__) && (defined(__ppc__) || defined(__ppc64__)))
#define TS_BIG_ENDIAN 1
#else
#define TS_BIG_ENDIAN 0
#endif
#endif

#if !defined(TS_PTR_SIZE)
#if UINTPTR_MAX == 0xFFFFFFFF
#define TS_PTR_SIZE 32
#else
#define TS_PTR_SIZE 64
#endif
#endif

#ifndef TS_NOINLINE
#if defined _WIN32 && !defined __GNUC__
#define TS_NOINLINE __declspec(noinline)
#else
#define TS_NOINLINE __attribute__((noinline))
#endif
#endif

// For static functions on the per-token path that also have rarely used callers: compilers stop inlining a large
// static function once it has a second caller. The web runtime needs these calls inlined even at -Os.
#ifndef TS_SPEED_INLINE
#if defined __OPTIMIZE_SIZE__ && !defined __EMSCRIPTEN__
#define TS_SPEED_INLINE static inline
#elif defined _WIN32 && !defined __GNUC__
#define TS_SPEED_INLINE static __forceinline
#else
#define TS_SPEED_INLINE static inline __attribute__((always_inline))
#endif
#endif
