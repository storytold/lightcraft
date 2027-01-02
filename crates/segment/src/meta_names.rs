//! The tensor names of Meta's own SAM 3.1 checkpoint (`sam3.1_multiplex`), as public safetensors conversions of it keep
//! them, in terms of the Hugging Face names the rest of this crate reads.
//!
//! SAM 3.1 has three feature pyramids after the backbone: the text detector's (`convs`), the click decoder's
//! (`interactive_convs`) and the video tracker's (`propagation_convs`), and two mask decoders: the click decoder
//! (`interactive_sam_mask_decoder`, built as SAM 3's) and the video tracker's. LightCraft uses the first two pyramids and
//! the click decoder.
//!
//! Modified work (Apache License 2.0, §4(b)): the names of the parts SAM 3.1 shares with SAM 3 are ported by the LightCraft
//! contributors in 2026 from the conversion script of Hugging Face Transformers
//! (`models/sam3_video/convert_sam3_video_to_hf.py`), Copyright The HuggingFace Team and Meta Platforms, Inc.; translated to
//! Rust and restructured. See NOTICE.

/// What the names of SAM 3.1's click decoder start with: SAM 3 has none, and its original checkpoint isn't read.
pub const CLICK_DECODER: &str = "tracker.model.interactive_sam_mask_decoder.";

const POSITIONS: &str = "tracker.model.interactive_sam_prompt_encoder.pe_layer.positional_encoding_gaussian_matrix";

/// Where the numbers of one of Meta's tensors go.
#[derive(Debug, PartialEq)]
pub enum Place {
    /// The tensor under another name.
    Same(String),
    /// The query, key and value projections, one after the other along the first axis.
    Qkv([String; 3]),
    /// `[1, 1 + n, d]` positions without the first, the class token's, which SAM 3 doesn't use.
    WithoutClassToken(String),
    /// The positions of clicks, which are also the image's: one tensor here, two in the Hugging Face format. (The `image_pe_layer`
    /// next to it is the video tracker's, with other numbers.)
    Positions([&'static str; 2]),
    /// Row `.1` of a tensor of [`POINT_ROWS`] rows.
    Row(String, usize),
}

/// Rows of the click embedding: one tensor each in Meta's checkpoint.
pub const POINT_ROWS: usize = 4;

/// What a part's names start with, in Meta's checkpoint and here, and what else changes in them, in this order. The first
/// part that matches counts.
type Part = (&'static str, &'static str, &'static [(&'static str, &'static str)]);

const PYRAMID: &[(&str, &str)] = &[
    (".dconv_2x2_0.", ".scale_layers.0."),
    (".dconv_2x2_1.", ".scale_layers.2."),
    (".dconv_2x2.", ".scale_layers.0."),
    (".conv_1x1.", ".proj1."),
    (".conv_3x3.", ".proj2."),
];

const PARTS: &[Part] = &[
    (
        "detector.backbone.vision_backbone.trunk.",
        "detector_model.vision_encoder.backbone.",
        &[
            ("patch_embed.proj.", "embeddings.patch_embeddings.projection."),
            ("pos_embed", "embeddings.position_embeddings"),
            ("ln_pre.", "layer_norm."),
            ("blocks.", "layers."),
            (".norm", ".layer_norm"),
            (".attn.proj.", ".attention.o_proj."),
            (".attn.", ".attention."),
        ],
    ),
    ("detector.backbone.vision_backbone.convs.", "detector_model.vision_encoder.neck.fpn_layers.", PYRAMID),
    ("detector.backbone.vision_backbone.interactive_convs.", "tracker_neck.fpn_layers.", PYRAMID),
    (
        "detector.backbone.language_backbone.encoder.",
        "detector_model.text_encoder.text_model.",
        &[
            ("token_embedding.", "embeddings.token_embedding."),
            ("positional_embedding", "embeddings.position_embedding.weight"),
            ("ln_final.", "final_layer_norm."),
            ("transformer.resblocks.", "encoder.layers."),
            (".attn.", ".self_attn."),
            (".ln_", ".layer_norm"),
            (".c_fc.", ".fc1."),
            (".c_proj.", ".fc2."),
        ],
    ),
    ("detector.backbone.language_backbone.resizer.", "detector_model.text_projection.", &[]),
    (
        "detector.transformer.encoder.",
        "detector_model.detr_encoder.",
        &[(".cross_attn_image.", ".cross_attn."), (".linear", ".mlp.fc"), (".norm", ".layer_norm"), (".out_proj.", ".o_proj.")],
    ),
    ("detector.transformer.decoder.norm.", "detector_model.detr_decoder.output_layer_norm.", &[]),
    (
        "detector.transformer.decoder.",
        "detector_model.detr_decoder.",
        &[
            (".cross_attn.", ".vision_cross_attn."),
            (".ca_text.", ".text_cross_attn."),
            (".catext_norm.", ".text_cross_attn_layer_norm."),
            (".norm1.", ".vision_cross_attn_layer_norm."),
            (".norm2.", ".self_attn_layer_norm."),
            (".norm3.", ".mlp_layer_norm."),
            (".linear", ".mlp.fc"),
            (".out_proj.", ".o_proj."),
            ("presence_token_head.", "presence_head."),
            ("presence_token_out_norm.", "presence_layer_norm."),
            ("bbox_embed.", "box_head."),
            ("boxRPB_embed_", "box_rpb_embed_"),
            (".layers.0.", ".layer1."),
            (".layers.1.", ".layer2."),
            (".layers.2.", ".layer3."),
        ],
    ),
    (
        "detector.dot_prod_scoring.",
        "detector_model.dot_product_scoring.",
        &[
            ("prompt_mlp.out_norm.", "text_mlp_out_norm."),
            ("prompt_mlp.layers.0.", "text_mlp.layer1."),
            ("prompt_mlp.layers.1.", "text_mlp.layer2."),
            ("prompt_proj.", "text_proj."),
            ("hs_proj.", "query_proj."),
        ],
    ),
    (
        "detector.segmentation_head.",
        "detector_model.mask_decoder.",
        &[
            ("mask_predictor.mask_embed.", "mask_embedder."),
            ("instance_seg_head.", "instance_projection."),
            ("semantic_seg_head.", "semantic_projection."),
            ("cross_attn_norm.", "prompt_cross_attn_norm."),
            ("cross_attend_prompt.", "prompt_cross_attn."),
            (".out_proj.", ".o_proj."),
        ],
    ),
    (
        "tracker.model.interactive_sam_mask_decoder.transformer.",
        "tracker_model.mask_decoder.transformer.",
        &[
            ("norm_final_attn.", "layer_norm_final_attn."),
            (".norm", ".layer_norm"),
            (".lin1.", ".proj_in."),
            (".lin2.", ".proj_out."),
            (".out_proj.", ".o_proj."),
        ],
    ),
    (
        CLICK_DECODER,
        "tracker_model.mask_decoder.",
        &[
            ("output_upscaling.0.", "upscale_conv1."),
            ("output_upscaling.1.", "upscale_layer_norm."),
            ("output_upscaling.3.", "upscale_conv2."),
            // the heads' layers are counted from the one after the first
            (".layers.0.", ".proj_in."),
            (".layers.1.", ".layers.0."),
            (".layers.2.", ".proj_out."),
        ],
    ),
    ("tracker.model.interactive_sam_prompt_encoder.", "tracker_model.prompt_encoder.", &[("point_embeddings.", "point_embed.")]),
    ("tracker.model.interactivity_no_mem_embed", "tracker_model.no_memory_embedding", &[]),
];

/// Where Meta's tensor `name` goes; `None` for one of a part LightCraft doesn't use (the video tracker, box prompts).
pub fn place(name: &str) -> Option<Place> {
    if name == POSITIONS {
        return Some(Place::Positions([
            "tracker_model.prompt_encoder.shared_embedding.positional_embedding",
            "tracker_model.shared_image_embedding.positional_embedding",
        ]));
    }
    let (rest, to, changes) = PARTS.iter().find_map(|(from, to, changes)| Some((name.strip_prefix(from)?, to, changes)))?;
    let rest = changes.iter().fold(rest.to_string(), |n, (from, to)| n.replace(from, to));
    let to = format!("{to}{rest}");
    if let Some((attention, kind)) = to.split_once(".qkv.").or_else(|| to.split_once(".in_proj_")) {
        return Some(Place::Qkv(["q", "k", "v"].map(|p| format!("{attention}.{p}_proj.{kind}"))));
    }
    if to.ends_with(".position_embeddings") {
        return Some(Place::WithoutClassToken(to));
    }
    if let Some(row) = to.strip_prefix("tracker_model.prompt_encoder.point_embed.") {
        let row = row.strip_suffix(".weight")?.parse().ok().filter(|r| *r < POINT_ROWS)?;
        return Some(Place::Row("tracker_model.prompt_encoder.point_embed.weight".into(), row));
    }
    Some(Place::Same(to))
}
