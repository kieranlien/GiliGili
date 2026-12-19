#include <cstdint>
#include <cstdio>
#include <vector>
#ifdef _WIN32
#include <fcntl.h>
#include <io.h>
#endif
#include "net.h"
#include "command.h"
#include "prepare.comp.hex.h"
#include "compose.comp.hex.h"
#include "rife_ops.h"

DEFINE_LAYER_CREATOR(Warp)

struct Frame {
    ncnn::VkMat pixels;
    ncnn::VkMat tensor;
};

static bool compile(ncnn::Pipeline &pipeline, const char *shader, int length, const ncnn::Option &opt) {
    std::vector<uint32_t> spirv;
    if (ncnn::compile_spirv_module(shader, length, opt, spirv)) return false;
    pipeline.set_optimal_local_size_xyz(8, 8, 1);
    return !pipeline.create(spirv.data(), spirv.size() * 4, {});
}

static int startup_error(uint8_t code) {
    const uint8_t message[] = {'G', 'G', 'F', 'E', code};
    std::fwrite(message, sizeof(message), 1, stdout);
    std::fflush(stdout);
    return code;
}

static int run() {
    if (ncnn::get_gpu_count() < 1 || !ncnn::get_gpu_device()) return startup_error(2);
    ncnn::Net net;
    net.opt.use_vulkan_compute = true;
    net.opt.use_fp16_storage = true;
    net.opt.use_fp16_arithmetic = false;
    net.opt.num_threads = 2;
    net.set_vulkan_device(ncnn::get_default_gpu_index());
    if (net.register_custom_layer("rife.Warp", Warp_layer_creator)) return startup_error(3);
    if (net.load_param("flownet.param") || net.load_model("flownet.bin")) return startup_error(5);
    auto device = ncnn::get_gpu_device();
    auto opt = net.opt;
    ncnn::VkBlobAllocator blobs(device);
    ncnn::VkStagingAllocator staging(device);
    opt.blob_vkallocator = opt.workspace_vkallocator = &blobs;
    opt.staging_vkallocator = &staging;
    ncnn::Pipeline prepare(device), compose(device);
    if (!compile(prepare, prepare_comp_data, sizeof(prepare_comp_data), opt) ||
        !compile(compose, compose_comp_data, sizeof(compose_comp_data), opt)) return startup_error(6);

    if (std::fwrite("GGFI\1", 5, 1, stdout) != 1 || std::fflush(stdout)) return 1;
    int scale = std::getchar();
    if (scale != 1 && scale != 2 && scale != 4) return 4;

    Frame previous;
    ncnn::VkMat phase;
    const size_t element = opt.use_fp16_storage ? 2 : 4;
    uint32_t shape[3];
    while (std::fread(shape, sizeof(shape), 1, stdin) == 1) {
        int w = shape[0], h = shape[1];
        if (w < 1 || h < 1 || w > 1920 || h > 1920 || w * h > 1920 * 1080) return 7;
        int block = scale * 32;
        int pw = (w + block - 1) / block * 32;
        int ph = (h + block - 1) / block * 32;
        ncnn::VkCompute cmd(device);
        std::vector<ncnn::vk_constant_type> geometry = {{w}, {h}, {pw}, {ph}, {scale}};
        auto read = [&](Frame &frame) {
            ncnn::Mat input(w, h, size_t(4));
            if (input.empty() || std::fread(input.data, 4, w*h, stdin) != size_t(w*h)) return false;
            cmd.record_clone(input, frame.pixels, opt);
            frame.tensor.create(pw, ph, 3, element, 1, &blobs);
            if (frame.pixels.empty() || frame.tensor.empty()) return false;
            auto grid = frame.tensor;
            grid.c = 1;
            cmd.record_pipeline(&prepare, {frame.pixels, frame.tensor}, geometry, grid);
            return true;
        };
        if (!shape[2]) {
            previous = {};
            if (!read(previous)) return 8;
        }
        Frame current;
        if (previous.pixels.w != w || previous.pixels.h != h || !read(current)) return 9;
        if (phase.w != pw || phase.h != ph) {
            ncnn::Mat midpoint(pw, ph, 1);
            midpoint.fill(0.5f);
            cmd.record_upload(midpoint, phase, opt);
        }
        auto ex = net.create_extractor();
        ex.set_blob_vkallocator(&blobs);
        ex.set_workspace_vkallocator(&blobs);
        ex.set_staging_vkallocator(&staging);
        ncnn::VkMat flow, mask, unpacked;
        if (ex.input("in0", previous.tensor) || ex.input("in1", current.tensor) ||
            ex.input("in2", phase) || ex.extract("327", flow, cmd) || ex.extract("332", mask, cmd)) return 10;
        device->convert_packing(flow, unpacked, 1, cmd, opt);
        if (unpacked.w != pw || unpacked.h != ph || unpacked.c != 4 ||
            mask.w != pw || mask.h != ph || mask.c != 1) return 11;
        ncnn::VkMat output(w, h, size_t(4), 1, &blobs);
        if (output.empty()) return 12;
        cmd.record_pipeline(&compose, {previous.pixels, current.pixels, unpacked, mask, output}, geometry, output);
        ncnn::Mat result;
        cmd.record_clone(output, result, opt);
        if (cmd.submit_and_wait() || result.empty()) return 13;
        previous = current;
        if (std::fwrite(result.data, 4, w*h, stdout) != size_t(w*h) || std::fflush(stdout)) return 14;
    }
    return 0;
}

int main() {
#ifdef _WIN32
    _setmode(_fileno(stdin), _O_BINARY);
    _setmode(_fileno(stdout), _O_BINARY);
#endif
    if (ncnn::create_gpu_instance()) return startup_error(2);
    int result = run();
    ncnn::destroy_gpu_instance();
    return result;
}
