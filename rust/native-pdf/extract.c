#include <limits.h>
#include <stddef.h>
#include <stdint.h>
#include <mupdf/fitz.h>
#include <poppler.h>

#ifdef _WIN32
#define EXPORT __declspec(dllexport)
#else
#define EXPORT __attribute__((visibility("default")))
#endif

typedef int (*emit_glyph)(void *, uint32_t, uint32_t, double, double, double, double);

EXPORT uint32_t z2o_pdf_native_abi(void) {
    return 1;
}

EXPORT int z2o_mupdf_extract(const uint8_t *data, size_t size, int page_number,
                             emit_glyph emit, void *user) {
    fz_context *ctx = fz_new_context(NULL, NULL, FZ_STORE_DEFAULT);
    if (!ctx) return 1;
    fz_stream *stream = NULL;
    fz_document *document = NULL;
    fz_stext_page *page = NULL;
    int result = 0;
    fz_var(stream);
    fz_var(document);
    fz_var(page);
    fz_var(result);
    fz_try(ctx) {
        fz_register_document_handlers(ctx);
        stream = fz_open_memory(ctx, data, size);
        document = fz_open_document_with_stream(ctx, "application/pdf", stream);
        fz_stext_options options = {0};
        page = fz_new_stext_page_from_page_number(ctx, document, page_number, &options);
        uint32_t line_index = 0;
        for (fz_stext_block *block = page->first_block; block && !result; block = block->next) {
            if (block->type != FZ_STEXT_BLOCK_TEXT) continue;
            for (fz_stext_line *line = block->u.t.first_line; line && !result; line = line->next) {
                for (fz_stext_char *glyph = line->first_char; glyph; glyph = glyph->next) {
                    fz_rect box = fz_rect_from_quad(glyph->quad);
                    if (emit(user, line_index, glyph->c, box.x0, box.y0, box.x1, box.y1)) {
                        result = 2;
                        break;
                    }
                }
                ++line_index;
            }
        }
    }
    fz_always(ctx) {
        fz_drop_stext_page(ctx, page);
        fz_drop_document(ctx, document);
        fz_drop_stream(ctx, stream);
    }
    fz_catch(ctx) {
        result = 1;
    }
    fz_drop_context(ctx);
    return result;
}

EXPORT int z2o_poppler_extract(const uint8_t *data, size_t size, int page_number,
                               emit_glyph emit, void *user) {
    GBytes *bytes = g_bytes_new_static(data, size);
    PopplerDocument *document = poppler_document_new_from_bytes(bytes, NULL, NULL);
    g_bytes_unref(bytes);
    if (!document) return 1;
    PopplerPage *page = poppler_document_get_page(document, page_number);
    if (!page) {
        g_object_unref(document);
        return 1;
    }
    char *text = poppler_page_get_text(page);
    PopplerRectangle *rects = NULL;
    guint count = 0;
    int result = 0;
    if (!text || !g_utf8_validate(text, -1, NULL)) {
        result = 1;
    } else if (*text) {
        if (!poppler_page_get_text_layout(page, &rects, &count)
            || g_utf8_strlen(text, -1) != count) {
            result = 1;
        } else {
            uint32_t line = 0;
            guint index = 0;
            for (const char *p = text; *p; p = g_utf8_next_char(p), ++index) {
                gunichar symbol = g_utf8_get_char(p);
                if (symbol == '\n') {
                    ++line;
                    continue;
                }
                PopplerRectangle r = rects[index];
                if (emit(user, line, symbol, r.x1, r.y1, r.x2, r.y2)) {
                    result = 2;
                    break;
                }
            }
        }
    }
    g_free(rects);
    g_free(text);
    g_object_unref(page);
    g_object_unref(document);
    return result;
}
