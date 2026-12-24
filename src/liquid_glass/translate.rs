#[cfg(test)]
use gpui_webgl::*;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::liquid_glass::shaders::*;

    fn all() -> Vec<(&'static str, &'static str, Stage, bool)> {
        vec![
            ("VS_QUAD", VS_QUAD, Stage::Vertex, true),
            ("FS_BLIT", FS_BLIT, Stage::Fragment, false),
            ("FS_BLUR", FS_BLUR, Stage::Fragment, false),
            ("VS_GLASS", VS_GLASS, Stage::Vertex, false),
            ("FS_GLASS", FS_GLASS, Stage::Fragment, false),
        ]
    }

    #[test]
    fn every_shader_translates_and_validates() {
        for (name, src, stage, flip) in all() {
            let t = translate(src, stage, flip).unwrap_or_else(|e| panic!("{name}: {e:#}"));
            let (module, info) = module(&t, stage).unwrap_or_else(|e| panic!("{name}: {e:#}\n{}", t.glsl));
            // And on to the APIs.
            naga::back::wgsl::write_string(&module, &info, naga::back::wgsl::WriterFlags::empty())
                .unwrap_or_else(|e| panic!("{name} to WGSL: {e}"));
            #[cfg(target_os = "windows")]
            {
                let (code, entry) = gpui_webgl::backend::d3d11::hlsl(&module, &info, "main")
                    .unwrap_or_else(|e| panic!("{name} to HLSL: {e:#}"));
                assert_eq!(entry, "main");
                if !t.samplers.is_empty() {
                    assert!(code.contains("SamplerState u_"), "{name}: {code}");
                }
            }
        }
    }

    #[test]
    fn every_program_links_its_varyings() {
        for (vs, flip, fs) in [(VS_QUAD, true, FS_BLIT), (VS_QUAD, true, FS_BLUR), (VS_GLASS, false, FS_GLASS)] {
            let (v, f) = translate_program(vs, fs, flip).unwrap();
            module(&v, Stage::Vertex).unwrap();
            module(&f, Stage::Fragment).unwrap();
        }
    }

    #[test]
    fn the_glass_shader_keeps_its_body() {
        let t = translate(FS_GLASS, Stage::Fragment, false).unwrap();
        assert_eq!(t.samplers.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["u_bgTex", "u_blurTex"]);
        assert_eq!(t.uniforms.len(), 18, "{:?}", t.uniforms);
        // Everything from the first function on is the library's, but for the renamed
        // output and the sampler calls.
        let from = |s: &str| s[s.find("float rrSDF").unwrap()..].to_string();
        let theirs = from(FS_GLASS)
            .replace("gl_FragColor", "cc_FragColor")
            .replace("texture2D(u_bgTex,", "texture(sampler2D(u_bgTex, u_bgTex_sampler),")
            .replace("texture2D(u_blurTex,", "texture(sampler2D(u_blurTex, u_blurTex_sampler),");
        assert_eq!(from(&t.glsl).replace("\r", "").trim_end(), theirs.replace("\r", "").trim_end());
    }
}

