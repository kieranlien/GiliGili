#include <sys/stat.h>
#include <sys/sysmacros.h>
#include <unistd.h>
#include <drm_fourcc.h>
#include <libavutil/hwcontext.h>
#include <libavutil/hwcontext_vaapi.h>
#include <va/va_drmcommon.h>
#include "video/vaapi.h"
#include "video/fmt-conversion.h"
#include "video/mp_image_pool.h"
#include "video/sws_utils.h"
#include <glslang/Include/glslang_c_interface.h>
#include <glslang/Public/resource_limits_c.h>
#include <libplacebo/cache.h>
#include <libplacebo/vulkan.h>
#include "osdep/threads.h"
#include "video/out/drm_params.h"
#include "video/out/gpu/context.h"
#include "video/out/gpu/libmpv_gpu.h"
#include "video/out/placebo/ra_pl.h"
#include "video/out/placebo/utils.h"

enum { INIT = 0x474701, TARGET = 0x474702 };

struct slot {
    pl_tex image, shared;
    VkSemaphore semaphore;
    bool held;
};

struct output {
    uint32_t width, height, index;
    int fd;
    uint32_t stride, offset;
    bool ten_bit, mirror;
    int ready;
    uint8_t *pixels;
    float max_luma, max_cll;
};

struct state {
    struct mp_image_pool *pool;
    struct mp_sws_context *sws;
    struct ra_ctx ra;
    struct ra_tex target;
    mpv_drm_params_v2 drm;
    pl_log log;
    pl_vk_inst instance;
    pl_vulkan vk;
    pl_cache cache;
    mp_thread compiler;
    bool warming, processed_only;
    PFN_vkGetSemaphoreFdKHR export_fd;
    struct output *out;
    struct slot slots[5];
};

struct config {
    int render_fd;
    uint32_t max_size;
    bool compute;
    struct state *state;
    bool (*download)(struct state *, uint32_t, uint8_t *, size_t);
    void (*trim)(struct state *, uint32_t);
};

struct plane {
    const uint8_t *data;
    int fd, stride;
    uint32_t offset;
    uint64_t modifier;
};

struct decoded {
    struct mp_image *owner;
    void (*release)(struct mp_image *);
    bool (*download)(struct mp_image *, struct decoded *);
    struct plane planes[2];
    int width, height;
    bool ten_bit;
    double pts;
    uint32_t primaries, transfer, matrix, range;
    float chroma_x, chroma_y;
    float mastering_primaries[8], min_luma, max_luma, max_cll, max_fall;
};

struct request {
    void *priv;
    bool (*accept)(void *, const struct decoded *);
};

static void release_image(struct mp_image *image)
{
    talloc_free(image);
}

static bool cpu_planes(struct mp_image *image, struct decoded *out)
{
    if (!image || (image->imgfmt != IMGFMT_NV12 && image->imgfmt != IMGFMT_P010))
        return false;
    out->ten_bit = image->imgfmt == IMGFMT_P010;
    out->width = image->w;
    out->height = image->h;
    for (int i = 0; i < 2; i++) {
        if (!image->planes[i] || image->stride[i] <= 0)
            return false;
        out->planes[i] = (struct plane){
            .fd = -1, .data = image->planes[i], .stride = image->stride[i],
        };
    }
    out->owner = image;
    out->release = release_image;
    return true;
}

static bool download_image(struct mp_image *image, struct decoded *out)
{
    struct mp_image *sw = mp_image_hw_download(image, NULL);
    if (cpu_planes(sw, out))
        return true;
    talloc_free(sw);
    return false;
}

static bool va_planes(struct state *s, struct mp_image *image, struct decoded *out)
{
    VADisplay display = ra_get_native_resource(s->ra.ra, "VADisplay");
    if (!display || !image->hwctx)
        return false;
    AVHWFramesContext *frames = (void *)image->hwctx->data;
    AVVAAPIDeviceContext *va = frames->device_ctx->hwctx;
    if (va->display != display)
        return false;
    VASurfaceID id = va_surface_id(image);
    VADRMPRIMESurfaceDescriptor desc = {0};
    if (vaSyncSurface2(display, id, 200000000) != VA_STATUS_SUCCESS ||
        vaExportSurfaceHandle(display, id, VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME_2,
            VA_EXPORT_SURFACE_READ_ONLY | VA_EXPORT_SURFACE_SEPARATE_LAYERS, &desc) != VA_STATUS_SUCCESS)
        return false;
    bool valid = false;
    if (desc.num_layers != 2 || desc.num_objects > 4 ||
        (desc.fourcc != VA_FOURCC_NV12 && desc.fourcc != VA_FOURCC_P010))
        goto done;
    out->ten_bit = desc.fourcc == VA_FOURCC_P010;
    for (int i = 0; i < 2; i++) {
        uint32_t format = out->ten_bit ? (i ? DRM_FORMAT_GR1616 : DRM_FORMAT_R16)
                                       : (i ? DRM_FORMAT_GR88 : DRM_FORMAT_R8);
        uint32_t obj = desc.layers[i].object_index[0];
        if (desc.layers[i].drm_format != format || desc.layers[i].num_planes != 1 ||
            obj >= desc.num_objects || desc.objects[obj].drm_format_modifier == DRM_FORMAT_MOD_INVALID)
            goto done;
        out->planes[i] = (struct plane){
            .fd = desc.objects[obj].fd, .modifier = desc.objects[obj].drm_format_modifier,
            .offset = desc.layers[i].offset[0], .stride = desc.layers[i].pitch[0],
        };
    }
    out->owner = mp_image_new_ref(image);
    out->release = release_image;
    out->download = download_image;
    valid = out->owner != NULL;
done:
    if (!valid) {
        for (int i = 0; i < desc.num_objects && i < 4; i++)
            close(desc.objects[i].fd);
    } else {
        for (int i = 0; i < desc.num_objects; i++) {
            if (desc.objects[i].fd != out->planes[0].fd && desc.objects[i].fd != out->planes[1].fd)
                close(desc.objects[i].fd);
        }
    }
    return valid;
}

bool giligili_decoded(struct libmpv_gpu_context *ctx, mpv_render_param *params, struct mp_image *image)
{
    struct output *out = get_mpv_render_param(params, (mpv_render_param_type)TARGET, NULL);
    if (image && out) {
        out->max_luma = image->params.color.hdr.max_luma;
        out->max_cll = image->params.color.hdr.max_cll;
    }
    struct request *request = get_mpv_render_param(params, (mpv_render_param_type)0x474703, NULL);
    if (!request || !image || !image->bufs[0])
        return false;
    struct state *s = ctx->priv;
    if (s->processed_only)
        return false;
    struct mp_image_params resolved = image->params;
    mp_image_params_guess_csp(&resolved);
    const struct mp_image_params *p = &resolved;
    if (p->vflip || p->rotate || p->repr.dovi || image->enhancement_layer ||
        p->crop.x0 || p->crop.y0 || p->crop.x1 != p->w || p->crop.y1 != p->h ||
        p->w < 1 || p->h < 1 || p->w > 16384 || p->h > 16384)
        return false;
    const struct pl_hdr_metadata *hdr = &p->color.hdr;
    struct decoded frame = {
        .width = p->w, .height = p->h, .pts = image->pts,
        .primaries = p->color.primaries == PL_COLOR_PRIM_BT_709 ? 1 :
                     p->color.primaries == PL_COLOR_PRIM_BT_2020 ? 2 :
                     p->color.primaries == PL_COLOR_PRIM_BT_601_525 ? 3 :
                     p->color.primaries == PL_COLOR_PRIM_BT_601_625 ? 4 : 0,
        .transfer = p->color.transfer == PL_COLOR_TRC_PQ ? 2 :
                    p->color.transfer == PL_COLOR_TRC_BT_1886 ? 1 :
                    p->color.transfer == PL_COLOR_TRC_SRGB ? 3 :
                    p->color.transfer == PL_COLOR_TRC_GAMMA22 ? 4 : 0,
        .matrix = p->repr.sys == PL_COLOR_SYSTEM_BT_709 ? 1 :
                  p->repr.sys == PL_COLOR_SYSTEM_BT_2020_NC ? 2 :
                  p->repr.sys == PL_COLOR_SYSTEM_BT_601 ? 3 : 0,
        .range = p->repr.levels == PL_COLOR_LEVELS_LIMITED ? 1 :
                 p->repr.levels == PL_COLOR_LEVELS_FULL ? 2 : 0,
        .mastering_primaries = {
            hdr->prim.red.x, hdr->prim.red.y, hdr->prim.green.x, hdr->prim.green.y,
            hdr->prim.blue.x, hdr->prim.blue.y, hdr->prim.white.x, hdr->prim.white.y,
        },
        .min_luma = hdr->min_luma,
        .max_luma = hdr->max_luma,
        .max_cll = hdr->max_cll,
        .max_fall = hdr->max_fall,
    };
    pl_chroma_location_offset(p->chroma_location, &frame.chroma_x, &frame.chroma_y);
    if (image->imgfmt == IMGFMT_VAAPI) {
        if (!va_planes(s, image, &frame))
            return false;
    } else {
        struct mp_image *sw = NULL;
        if (image->imgfmt == IMGFMT_NV12 || image->imgfmt == IMGFMT_P010) {
            sw = mp_image_new_ref(image);
        } else if (image->imgfmt == IMGFMT_420P || imgfmt2pixfmt(image->imgfmt) == AV_PIX_FMT_YUV420P10) {
            int format = image->imgfmt == IMGFMT_420P ? IMGFMT_NV12 : IMGFMT_P010;
            if (!s->pool) {
                s->pool = mp_image_pool_new(s);
                s->sws = mp_sws_alloc(s);
            }
            sw = mp_image_pool_get(s->pool, format, p->w, p->h);
            if (!sw)
                return false;
            mp_image_copy_attributes(sw, image);
            if (mp_sws_scale(s->sws, sw, image) < 0) {
                talloc_free(sw);
                return false;
            }
        }
        if (!cpu_planes(sw, &frame)) {
            talloc_free(sw);
            return false;
        }
    }
    bool accepted = request->accept(request->priv, &frame);
    if (frame.download) {
        close(frame.planes[0].fd);
        if (frame.planes[1].fd != frame.planes[0].fd)
            close(frame.planes[1].fd);
    }
    if (!accepted)
        release_image(frame.owner);
    return accepted;
}

bool giligili_size(mpv_render_param *params, int *width, int *height)
{
    struct output *out = get_mpv_render_param(params, (mpv_render_param_type)TARGET, NULL);
    if (!out || !out->width || !out->height || out->width > INT_MAX || out->height > INT_MAX)
        return false;
    *width = out->width;
    *height = out->height;
    return true;
}

static VkPhysicalDevice match_device(VkInstance instance, int fd)
{
    struct stat st;
    uint32_t count = 0;
    if (fstat(fd, &st) || vkEnumeratePhysicalDevices(instance, &count, NULL) || !count)
        return NULL;
    VkPhysicalDevice *devices = talloc_array(NULL, VkPhysicalDevice, count);
    VkPhysicalDevice found = NULL;
    if (vkEnumeratePhysicalDevices(instance, &count, devices) == VK_SUCCESS) {
        for (uint32_t i = 0; i < count; i++) {
            VkPhysicalDeviceDrmPropertiesEXT drm = {
                .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DRM_PROPERTIES_EXT,
            };
            VkPhysicalDeviceProperties2 props = {
                .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2, .pNext = &drm,
            };
            vkGetPhysicalDeviceProperties2(devices[i], &props);
            if (drm.hasRender && makedev(drm.renderMajor, drm.renderMinor) == st.st_rdev) {
                found = devices[i];
                break;
            }
        }
    }
    talloc_free(devices);
    return found;
}

static void trim(struct state *s, uint32_t mask)
{
    if (s->pool && (mask & (1u << (MP_ARRAY_SIZE(s->slots) - 1))))
        mp_image_pool_clear(s->pool);
    for (int i = 0; i < MP_ARRAY_SIZE(s->slots); i++) {
        if (!(mask & (1u << i)))
            continue;
        struct slot *slot = &s->slots[i];
        pl_tex_destroy(s->vk->gpu, &slot->image);
        pl_tex_destroy(s->vk->gpu, &slot->shared);
        slot->held = false;
    }
}

static bool download(struct state *s, uint32_t index, uint8_t *data, size_t len)
{
    if (index >= MP_ARRAY_SIZE(s->slots))
        return false;
    pl_tex image = s->slots[index].image;
    return image && len == (size_t)image->params.w * image->params.h * 4 &&
           pl_tex_download(s->vk->gpu, pl_tex_transfer_params(.tex = image, .ptr = data));
}

static void *warm_compiler(void *unused)
{
    const glslang_input_t input = {
        .language = GLSLANG_SOURCE_GLSL,
        .stage = GLSLANG_STAGE_VERTEX,
        .client = GLSLANG_CLIENT_VULKAN,
        .client_version = GLSLANG_TARGET_VULKAN_1_0,
        .target_language = GLSLANG_TARGET_SPV,
        .target_language_version = GLSLANG_TARGET_SPV_1_0,
        .code = "#version 450\nvoid main() {}",
        .resource = glslang_default_resource(),
    };
    glslang_shader_t *shader = glslang_shader_create(&input);
    if (shader) {
        glslang_shader_preprocess(shader, &input);
        glslang_shader_delete(shader);
    }
    return NULL;
}

static int init(struct libmpv_gpu_context *ctx, mpv_render_param *params)
{
    struct config *cfg = get_mpv_render_param(params, (mpv_render_param_type)INIT, NULL);
    if (!cfg)
        return MPV_ERROR_INVALID_PARAMETER;
    struct state *s = ctx->priv = talloc_zero(NULL, struct state);
    s->log = mppl_log_create(s, ctx->log);
    s->instance = pl_vk_inst_create(s->log, NULL);
    if (!s->instance)
        return MPV_ERROR_UNSUPPORTED;
    VkInstance instance = s->instance->instance;
    VkPhysicalDevice device = NULL;
    if (cfg->render_fd >= 0) {
        device = match_device(instance, cfg->render_fd);
        if (!device)
            return MPV_ERROR_UNSUPPORTED;
    }
    const char *extensions[] = {
        VK_EXT_QUEUE_FAMILY_FOREIGN_EXTENSION_NAME,
        VK_KHR_EXTERNAL_SEMAPHORE_FD_EXTENSION_NAME,
    };
    s->vk = pl_vulkan_create(s->log, &(struct pl_vulkan_params) {
        .instance = instance, .device = device, .queue_count = 1,
        .extensions = extensions, .num_extensions = device ? MP_ARRAY_SIZE(extensions) : 0,
    });
    if (!s->vk)
        return MPV_ERROR_UNSUPPORTED;
    VkPhysicalDeviceProperties props;
    vkGetPhysicalDeviceProperties(s->vk->phys_device, &props);
    s->processed_only = props.vendorID == 0x10de;
    s->cache = pl_cache_create(pl_cache_params(.max_total_size = 8 * 1024 * 1024));
    pl_gpu_set_cache(s->vk->gpu, s->cache);
    s->warming = mp_thread_create(&s->compiler, warm_compiler, NULL) == 0;
    s->export_fd = (PFN_vkGetSemaphoreFdKHR)vkGetDeviceProcAddr(s->vk->device, "vkGetSemaphoreFdKHR");
    s->ra.global = ctx->global;
    s->ra.log = ctx->log;
    s->ra.ra = ra_create_pl(s->vk->gpu, ctx->log);
    if (!s->ra.ra)
        return MPV_ERROR_UNSUPPORTED;
    ctx->ra_ctx = &s->ra;
    s->drm = (mpv_drm_params_v2){.fd = -1, .render_fd = cfg->render_fd};
    ra_add_native_resource(s->ra.ra, "drm_params_v2", &s->drm);
    cfg->state = s;
    cfg->max_size = s->vk->gpu->limits.max_tex_2d_dim;
    cfg->compute = s->vk->gpu->glsl.compute;
    cfg->download = download;
    cfg->trim = trim;
    return 0;
}

static int wrap(struct libmpv_gpu_context *ctx, mpv_render_param *params, struct ra_tex **tex)
{
    struct state *s = ctx->priv;
    struct output *out = get_mpv_render_param(params, (mpv_render_param_type)TARGET, NULL);
    if (!out || out->index >= MP_ARRAY_SIZE(s->slots) || !out->width || !out->height)
        return MPV_ERROR_INVALID_PARAMETER;
    struct slot *slot = &s->slots[out->index];
    pl_gpu gpu = s->vk->gpu;
    pl_fmt fmt = pl_find_named_fmt(gpu, out->ten_bit ? "rgb10a2" : "rgba8");
    if (!fmt || !pl_tex_recreate(gpu, &slot->image, pl_tex_params(
            .w = out->width, .h = out->height, .format = fmt,
            .renderable = true, .blit_src = true, .blit_dst = true, .host_readable = true)) ||
        !mppl_wrap_tex(s->ra.ra, slot->image, &s->target))
        return MPV_ERROR_UNSUPPORTED;
    s->out = out;
    *tex = &s->target;
    return 0;
}

static bool share(struct state *s, struct slot *slot, struct output *out)
{
    pl_gpu gpu = s->vk->gpu;
    if (!s->export_fd || !(gpu->import_caps.tex & PL_HANDLE_DMA_BUF))
        return false;
    if (!slot->shared) {
        off_t size = lseek(out->fd, 0, SEEK_END);
        if (size <= 0 || lseek(out->fd, 0, SEEK_SET) < 0)
            return false;
        slot->shared = pl_tex_create(gpu, pl_tex_params(
            .w = out->width, .h = out->height, .format = slot->image->params.format,
            .blit_dst = true, .import_handle = PL_HANDLE_DMA_BUF,
            .shared_mem = {.handle.fd = out->fd, .size = size, .stride_w = out->stride,
                           .offset = out->offset, .drm_format_mod = 0}));
        if (!slot->shared)
            return false;
    }
    if (!slot->semaphore) {
        VkExportSemaphoreCreateInfo export = {
            .sType = VK_STRUCTURE_TYPE_EXPORT_SEMAPHORE_CREATE_INFO,
            .handleTypes = VK_EXTERNAL_SEMAPHORE_HANDLE_TYPE_SYNC_FD_BIT,
        };
        VkSemaphoreCreateInfo info = {
            .sType = VK_STRUCTURE_TYPE_SEMAPHORE_CREATE_INFO, .pNext = &export,
        };
        if (vkCreateSemaphore(s->vk->device, &info, NULL, &slot->semaphore))
            return false;
    }
    if (slot->held) {
        pl_vulkan_release_ex(gpu, pl_vulkan_release_params(
            .tex = slot->shared, .layout = VK_IMAGE_LAYOUT_GENERAL, .qf = VK_QUEUE_FAMILY_FOREIGN_EXT));
        slot->held = false;
    }
    pl_tex_blit(gpu, pl_tex_blit_params(
        .src = slot->image, .dst = slot->shared,
        .src_rc = {.x0 = out->mirror ? out->width : 0, .x1 = out->mirror ? 0 : out->width,
                   .y1 = out->height, .z1 = 1}));
    if (!pl_vulkan_hold_ex(gpu, pl_vulkan_hold_params(
            .tex = slot->shared, .layout = VK_IMAGE_LAYOUT_GENERAL,
            .qf = VK_QUEUE_FAMILY_FOREIGN_EXT, .semaphore.sem = slot->semaphore)))
        return false;
    slot->held = true;
    VkSemaphoreGetFdInfoKHR info = {
        .sType = VK_STRUCTURE_TYPE_SEMAPHORE_GET_FD_INFO_KHR,
        .semaphore = slot->semaphore, .handleType = VK_EXTERNAL_SEMAPHORE_HANDLE_TYPE_SYNC_FD_BIT,
    };
    return s->export_fd(s->vk->device, &info, &out->ready) == VK_SUCCESS;
}

static void done(struct libmpv_gpu_context *ctx, bool synced)
{
    struct state *s = ctx->priv;
    struct output *out = s->out;
    s->out = NULL;
    if (out->pixels) {
        if (download(s, out->index, out->pixels, (size_t)out->width * out->height * 4))
            out->pixels = NULL;
    } else if (!share(s, &s->slots[out->index], out)) {
        out->ready = -1;
    }
}

static void destroy(struct libmpv_gpu_context *ctx)
{
    struct state *s = ctx->priv;
    if (!s)
        return;
    if (s->vk) {
        if (s->warming)
            mp_thread_join(s->compiler);
        pl_gpu_finish(s->vk->gpu);
        trim(s, UINT32_MAX);
        for (int i = 0; i < MP_ARRAY_SIZE(s->slots); i++)
            vkDestroySemaphore(s->vk->device, s->slots[i].semaphore, NULL);
        if (s->ra.ra)
            s->ra.ra->fns->destroy(s->ra.ra);
        pl_vulkan_destroy(&s->vk);
        pl_cache_destroy(&s->cache);
    }
    pl_vk_inst_destroy(&s->instance);
    pl_log_destroy(&s->log);
}

const struct libmpv_gpu_context_fns libmpv_gpu_context_vulkan = {
    .api_name = "giligili-vulkan-v2",
    .init = init,
    .wrap_fbo = wrap,
    .done_frame = done,
    .destroy = destroy,
};
