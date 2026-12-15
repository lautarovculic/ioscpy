// Metal renderer for the mirror window.
//
// Why this exists: minifb's macOS backend takes a `&[u32]`, uploads it with
// replaceRegion, and samples the texture with mag_filter::nearest. That means
// every frame has to be assembled in CPU memory at the window's full backing
// resolution (2x on retina, ~14 MB) and then copied over the PCIe bus. A profile
// put that at two thirds of the process's CPU time.
//
// The video itself never needs to be in CPU memory. VideoToolbox decodes into a
// CVPixelBuffer backed by an IOSurface, which is a buffer the GPU can sample
// directly. So the frame goes straight from the decoder into a Metal texture, and
// the window server does the scaling with a linear sampler: one pass, on the GPU,
// for the cost of updating one texture.
//
// The window and the input handling still come from minifb. We take its NSWindow,
// put our own CAMetalLayer over the content view, and let minifb keep owning
// events. Only the pixel path is replaced.

#import <Cocoa/Cocoa.h>
#import <Metal/Metal.h>
#import <MetalKit/MetalKit.h>
#import <CoreVideo/CoreVideo.h>
#import <QuartzCore/QuartzCore.h>

#include <stdint.h>
#include <math.h>

// The layer-backed view. Declared here rather than in a header because nothing
// outside this file needs it: Rust only sees the opaque handle and the four
// functions at the bottom.
@interface IoscpyMetalView : NSView
@end

struct IoscpyRenderer {
    void *layer;    // CAMetalLayer, +1
    void *device;   // id<MTLDevice>, +1
    void *queue;    // id<MTLCommandQueue>, +1
    void *pipeline; // id<MTLRenderPipelineState>, +1
    void *sidebarTex; // id<MTLTexture>, +1, recreated when the strip size changes
    void *sampler;  // id<MTLSamplerState>, +1
    void *view;     // IoscpyMetalView, unretained: the window owns it
    void *window;   // NSWindow, unretained
    // One texture per in-flight surface, keyed by its IOSurface id. Reusing them
    // matters: allocating a texture per frame stalls on the GPU's allocator.
    CVMetalTextureCacheRef textureCache;
    // The frame to draw, handed over by Rust. Drawn and released when the layer
    // asks for it.
    CVPixelBufferRef pending;
    // Geometry of the content area inside the drawable, in pixels from the top
    // left. The sidebar strip is reused by the window server's clear colour.
    int contentX, contentY, contentW, contentH;
    int drawableW, drawableH;
    float clearR, clearG, clearB, clearA;
    // Sidebar strip, drawn on the CPU into `sidebarPixels` and uploaded each time
    // the highlight changes. It is 56 points wide, so this costs nothing next to
    // the video it sits beside.
    unsigned char *sidebarPixels;
    int sidebarW, sidebarH;
};

@implementation IoscpyMetalView

// A layer-backed view turns its backing layer into a CAMetalLayer on request,
// which is how the window server ends up compositing our drawable for free.
+ (Class)layerClass {
    return [CAMetalLayer class];
}

- (BOOL)isOpaque {
    return YES;
}

@end

static NSString *const kShaderSource = @""
    "#include <metal_stdlib>\n"
    "using namespace metal;\n"
    "struct VOut { float4 pos [[position]]; float2 uv; };\n"
    "vertex VOut v_main(uint vid [[vertex_id]]) {\n"
    "    // Full-target triangle strip, flipped so the texture's first row is the\n"
    "    // top of the screen (VideoToolbox gives top-down rows).\n"
    "    float2 p[4] = { float2(-1.0, 1.0), float2(1.0, 1.0),\n"
    "                    float2(-1.0, -1.0), float2(1.0, -1.0) };\n"
    "    float2 t[4] = { float2(0.0, 0.0), float2(1.0, 0.0),\n"
    "                    float2(0.0, 1.0), float2(1.0, 1.0) };\n"
    "    VOut o; o.pos = float4(p[vid], 0.0, 1.0); o.uv = t[vid]; return o;\n"
    "}\n"
    "fragment float4 f_main(VOut in [[stage_in]],\n"
    "                       texture2d<float> tex [[texture(0)]],\n"
    "                       sampler s [[sampler(0)]]) {\n"
    "    return tex.sample(s, in.uv);\n"
    "}\n";

static id<MTLRenderPipelineState> buildPipeline(id<MTLDevice> device) {
    NSError *err = nil;
    id<MTLLibrary> lib = [device newLibraryWithSource:kShaderSource options:nil error:&err];
    if (!lib) {
        NSLog(@"[ioscpy] metal shader failed: %@", err);
        return nil;
    }
    MTLRenderPipelineDescriptor *d = [MTLRenderPipelineDescriptor new];
    d.vertexFunction = [lib newFunctionWithName:@"v_main"];
    d.fragmentFunction = [lib newFunctionWithName:@"f_main"];
    d.colorAttachments[0].pixelFormat = MTLPixelFormatBGRA8Unorm;
    return [device newRenderPipelineStateWithDescriptor:d error:&err];
}

void *ioscpy_renderer_new(void *ns_window, void *content_view, int width, int height) {
    @autoreleasepool {
        NSWindow *window = (__bridge NSWindow *)ns_window;
        NSView *existing = (__bridge NSView *)content_view;
        if (!window || !existing) {
            return NULL;
        }

        // Put our layer-backed view over the existing content view rather than
        // replacing it: minifb's own view owns the event handling we still rely
        // on, and swapping it out would take the cursor and key callbacks with it.
        IoscpyMetalView *view =
            [[IoscpyMetalView alloc] initWithFrame:existing.bounds];
        // Sized by ioscpy_renderer_sync_size against the visible content area,
        // not by AppKit, which would stretch it under the title bar.
        view.autoresizingMask = NSViewNotSizable;
        // Without this the view has no layer at all, `view.layer` is nil, and every
        // draw call silently does nothing: the window then shows whatever was
        // behind it, which reads as a white screen with no error anywhere.
        view.wantsLayer = YES;
        // layerClass is only consulted while AppKit creates the backing layer, and
        // by the time a view has been added to a layer-backed hierarchy it already
        // has an NSViewBackingLayer. Assigning the layer ourselves is what actually
        // makes it a CAMetalLayer.
        CAMetalLayer *attached = [CAMetalLayer layer];
        view.layer = attached;
        [existing addSubview:view];

        id<MTLDevice> device = MTLCreateSystemDefaultDevice();
        if (!device) {
            NSLog(@"[ioscpy] no Metal device");
            return NULL;
        }

        CAMetalLayer *layer = attached;
        if (![layer isKindOfClass:[CAMetalLayer class]]) {
            NSLog(@"[ioscpy] content view has no CAMetalLayer (%@)", layer);
            return NULL;
        }
        layer.device = device;
        layer.pixelFormat = MTLPixelFormatBGRA8Unorm;
        // 2: the window server upscales for us, so the drawable only needs to be
        // large enough to hold the device's own resolution.
        // 1x deliberately. The drawable is the size of the phone's own picture, so
        // the window server scales it to however big the window is, on the GPU.
        // Rendering at 2x instead would quadruple the pixels upload for sharpness
        // nobody can see at arm's length.
        layer.contentsScale = 1.0;
        // Opaque and never triple buffered: a mirror should show the newest frame,
        // and a third buffer just adds a frame of latency.
        layer.opaque = YES;
        layer.framebufferOnly = YES;
        layer.maximumDrawableCount = 2;

        id<MTLCommandQueue> queue = [device newCommandQueue];
        id<MTLRenderPipelineState> pipeline = buildPipeline(device);
        if (!queue || !pipeline) {
            return NULL;
        }

        // Linear, not nearest: that is the whole point of drawing at 1x. The
        // window server ends up scaling the drawable to the display, and doing it
        // here first keeps it to one resample instead of two.
        MTLSamplerDescriptor *sd = [MTLSamplerDescriptor new];
        sd.minFilter = MTLSamplerMinMagFilterLinear;
        sd.magFilter = MTLSamplerMinMagFilterLinear;
        sd.sAddressMode = MTLSamplerAddressModeClampToEdge;
        sd.tAddressMode = MTLSamplerAddressModeClampToEdge;
        id<MTLSamplerState> sampler = [device newSamplerStateWithDescriptor:sd];

        CVMetalTextureCacheRef cache = NULL;
        CVMetalTextureCacheCreate(kCFAllocatorDefault, NULL, device, NULL, &cache);
        if (!cache) {
            return NULL;
        }

        struct IoscpyRenderer *r = calloc(1, sizeof(struct IoscpyRenderer));
        // CFBridgingRetain hands back a +1 void*, which is what a plain C struct
        // can hold without ARC involvement.
        r->layer = (void *)CFBridgingRetain(layer);
        r->device = (void *)CFBridgingRetain(device);
        r->queue = (void *)CFBridgingRetain(queue);
        r->pipeline = (void *)CFBridgingRetain(pipeline);
        r->sampler = (void *)CFBridgingRetain(sampler);
        // Unretained: the view and window are owned by AppKit, and outlive this
        // renderer as long as the window is open.
        r->view = (__bridge void *)view;
        r->window = (__bridge void *)window;
        r->textureCache = cache;
        r->drawableW = width;
        r->drawableH = height;
        r->clearR = 0.08f;
        r->clearG = 0.08f;
        r->clearB = 0.09f;
        r->clearA = 1.0f;
        return r;
    }
}

void ioscpy_renderer_set_content(void *handle, int x, int y, int w, int h, float clearR,
                                 float clearG, float clearB) {
    struct IoscpyRenderer *r = handle;
    if (!r) {
        return;
    }
    r->contentX = x;
    r->contentY = y;
    r->contentW = w;
    r->contentH = h;
    r->clearR = clearR;
    r->clearG = clearG;
    r->clearB = clearB;
}

// Upload the sidebar strip. The pixels are RGBA8 in the 0xAARRGGBB layout the
// software window uses, which is BGRA in memory on little-endian, so they can go
// straight into a BGRA8Unorm texture.
void ioscpy_renderer_set_sidebar(void *handle, const void *pixels, int w, int h) {
    struct IoscpyRenderer *r = handle;
    if (!r || !pixels || w <= 0 || h <= 0) {
        return;
    }
    @autoreleasepool {
        id<MTLDevice> device = (__bridge id<MTLDevice>)r->device;
        id<MTLTexture> tex = (__bridge id<MTLTexture>)r->sidebarTex;
        if (!tex || (int)tex.width != w || (int)tex.height != h) {
            MTLTextureDescriptor *d = [MTLTextureDescriptor
                texture2DDescriptorWithPixelFormat:MTLPixelFormatBGRA8Unorm
                                             width:(NSUInteger)w
                                            height:(NSUInteger)h
                                         mipmapped:NO];
            d.usage = MTLTextureUsageShaderRead;
            tex = [device newTextureWithDescriptor:d];
            if (!tex) {
                return;
            }
            void *old = r->sidebarTex;
            r->sidebarTex = (void *)CFBridgingRetain(tex);
            if (old) {
                CFBridgingRelease(old);
            }
        }
        [tex replaceRegion:MTLRegionMake2D(0, 0, (NSUInteger)w, (NSUInteger)h)
               mipmapLevel:0
                 withBytes:pixels
               bytesPerRow:(NSUInteger)w * 4];
        r->sidebarW = w;
        r->sidebarH = h;
    }
}

// Keep the drawable the size of the view, in pixels, so it always covers the
// window. Scaling the layer to the picture's size instead left it tiny on a retina
// display and the window showed only the clear colour.
void ioscpy_renderer_sync_size(void *handle) {
    struct IoscpyRenderer *r = handle;
    if (!r) {
        return;
    }
    CAMetalLayer *layer = (__bridge CAMetalLayer *)r->layer;
    if (!layer) {
        return;
    }
    NSView *view = (__bridge NSView *)r->view;
    NSWindow *win = (__bridge NSWindow *)r->window;
    if (!view || !win) {
        return;
    }

    // minifb's window is a full-size-content-view window: the content view spans
    // the whole frame, including the strip the title bar floats over. Drawing
    // across all of it puts the top of the picture under the traffic lights and
    // leaves background showing at the bottom, which reads as a picture shifted
    // down by the title bar's height. contentLayoutRect is the part that is
    // actually visible, so the renderer's view is pinned to that.
    NSRect layout = win.contentLayoutRect;
    NSRect visible = [view.superview convertRect:layout fromView:nil];
    if (!NSEqualRects(view.frame, visible) && visible.size.height >= 1) {
        view.frame = visible;
    }

    CGFloat scale = win.backingScaleFactor;
    if (scale < 1.0) {
        scale = 1.0;
    }
    CGSize px = CGSizeMake(view.bounds.size.width * scale, view.bounds.size.height * scale);
    if (px.width < 1 || px.height < 1) {
        return;
    }
    layer.contentsScale = scale;
    if (layer.drawableSize.width != px.width || layer.drawableSize.height != px.height) {
        layer.drawableSize = px;
    }
    // Remembered, because the viewport math below needs the real drawable size and
    // the constructor's window-point figure is not it.
    r->drawableW = (int)px.width;
    r->drawableH = (int)px.height;
}

void ioscpy_renderer_submit_surface(void *handle, void *pixelBuffer) {
    struct IoscpyRenderer *r = handle;
    if (!r) {
        if (pixelBuffer) {
            CVPixelBufferRelease((CVPixelBufferRef)pixelBuffer);
        }
        return;
    }
    if (!pixelBuffer) {
        return;
    }
    // Latest frame wins. Dropping the one still waiting is correct for a mirror:
    // showing an older picture over the newest would just add latency, and the
    // surface is not worth holding a second of.
    if (r->pending) {
        CVPixelBufferRelease(r->pending);
    }
    r->pending = (CVPixelBufferRef)pixelBuffer;
}

// Called from the render loop: draw whatever is pending, or return 0 when there is
// nothing new (the caller then skips presenting entirely).
int ioscpy_renderer_draw(void *handle) {
    struct IoscpyRenderer *r = handle;
    if (!r || !r->pending) {
        return 0;
    }

    @autoreleasepool {
        CAMetalLayer *layer = (__bridge CAMetalLayer *)r->layer;
        id<CAMetalDrawable> drawable = [layer nextDrawable];
        if (!drawable) {
            return 0; // the layer is not on screen yet, try again next frame
        }

        // Wrap the decoder's buffer as a texture. This is a reference into the
        // IOSurface, not a copy: the pixels never reach CPU memory.
        CVMetalTextureRef texRef = NULL;
        size_t w = CVPixelBufferGetWidth(r->pending);
        size_t h = CVPixelBufferGetHeight(r->pending);
        CVReturn cvr = CVMetalTextureCacheCreateTextureFromImage(
            kCFAllocatorDefault, r->textureCache, r->pending, NULL,
            MTLPixelFormatBGRA8Unorm, w, h, 0, &texRef);
        if (cvr != kCVReturnSuccess || !texRef) {
            CVPixelBufferRelease(r->pending);
            r->pending = NULL;
            return 0;
        }
        id<MTLTexture> tex = CVMetalTextureGetTexture(texRef);

        MTLRenderPassDescriptor *pass = [MTLRenderPassDescriptor renderPassDescriptor];
        pass.colorAttachments[0].texture = drawable.texture;
        pass.colorAttachments[0].loadAction = MTLLoadActionClear;
        pass.colorAttachments[0].storeAction = MTLStoreActionStore;
        pass.colorAttachments[0].clearColor = MTLClearColorMake(r->clearR, r->clearG,
                                                               r->clearB, r->clearA);

        id<MTLCommandBuffer> cmd = [(__bridge id<MTLCommandQueue>)r->queue commandBuffer];
        id<MTLRenderCommandEncoder> enc = [cmd renderCommandEncoderWithDescriptor:pass];

        // Fit the picture into the content rectangle, keeping its aspect: the
        // window is not always the shape of the phone (rotation changes it), and
        // stretching would misreport touch coordinates the user sees.
        int vx = r->contentX, vy = r->contentY;
        int vw = r->contentW, vh = r->contentH;
        if (w > 0 && h > 0 && vw > 0 && vh > 0) {
            double scale = fmin((double)vw / (double)w, (double)vh / (double)h);
            int dw = (int)((double)w * scale);
            int dh = (int)((double)h * scale);
            vx = r->contentX + (vw - dw) / 2;
            // Metal's viewport origin is the bottom left, but the content
            // rectangle is expressed from the top, like the window geometry the
            // caller reasons about everywhere else.
            vy = r->drawableH - r->contentY - (vh - dh) / 2 - dh;
            vw = dw;
            vh = dh;
        }
        MTLViewport vp = {(double)vx, (double)vy, (double)vw, (double)vh, 0.0, 1.0};
        [enc setViewport:vp];
        [enc setRenderPipelineState:(__bridge id<MTLRenderPipelineState>)r->pipeline];
        [enc setFragmentTexture:tex atIndex:0];
        [enc setFragmentSamplerState:(__bridge id<MTLSamplerState>)r->sampler atIndex:0];
        [enc drawPrimitives:MTLPrimitiveTypeTriangleStrip vertexStart:0 vertexCount:4];

        // Sidebar on top of the clear colour, to the right of the picture. Same
        // pipeline: it is just another textured quad.
        id<MTLTexture> sbTex = (__bridge id<MTLTexture>)r->sidebarTex;
        if (sbTex && r->sidebarW > 0 && r->sidebarH > 0) {
            int sx = r->contentX + r->contentW;
            int sw = r->drawableW - sx;
            MTLViewport svp = {(double)sx, 0.0, (double)sw, (double)r->drawableH, 0.0, 1.0};
            [enc setViewport:svp];
            [enc setFragmentTexture:sbTex atIndex:0];
            [enc drawPrimitives:MTLPrimitiveTypeTriangleStrip vertexStart:0 vertexCount:4];
        }
        [enc endEncoding];

        // Everything the GPU still needs has to survive until it has run. The
        // texture object is a reference into the pixel buffer, and the buffer holds
        // the IOSurface, so both are released only after this command buffer
        // completes. Releasing either before then leaves the GPU sampling freed
        // memory, which crashes in the driver rather than in a way that looks like
        // a lifetime bug.
        CVPixelBufferRef releasing = r->pending;
        r->pending = NULL;
        // Retain the wrapper for the handler, then let go of this scope's
        // reference: one owner, released once, after the GPU is finished.
        CVMetalTextureRef held = (CVMetalTextureRef)CFRetain(texRef);
        CFRelease(texRef);
        [cmd addCompletedHandler:^(id<MTLCommandBuffer> _Nonnull _) {
            @autoreleasepool {
                CFRelease(held);
                CVPixelBufferRelease(releasing);
            }
        }];

        [cmd presentDrawable:drawable];
        [cmd commit];
    }
    return 1;
}

int ioscpy_renderer_drawable_size(void *handle, int *w, int *h) {
    struct IoscpyRenderer *r = handle;
    if (!r || !r->layer) {
        return 0;
    }
    CGSize size = ((__bridge CAMetalLayer *)r->layer).drawableSize;
    if (w) {
        *w = (int)size.width;
    }
    if (h) {
        *h = (int)size.height;
    }
    return size.width > 0 && size.height > 0;
}

void ioscpy_renderer_free(void *handle) {
    struct IoscpyRenderer *r = handle;
    if (!r) {
        return;
    }
    if (r->pending) {
        CVPixelBufferRelease(r->pending);
        r->pending = NULL;
    }
    if (r->textureCache) {
        CFRelease(r->textureCache);
    }
    if (r->sidebarTex) {
        CFBridgingRelease(r->sidebarTex);
    }
    CFBridgingRelease(r->layer);
    CFBridgingRelease(r->device);
    CFBridgingRelease(r->queue);
    CFBridgingRelease(r->pipeline);
    CFBridgingRelease(r->sampler);
    free(r);
}
