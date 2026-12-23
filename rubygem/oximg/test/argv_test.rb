# frozen_string_literal: true

require "test_helper"

# What a Ruby call turns into, without running anything. The CLI's
# grammar is the contract between the two halves, so it is pinned here
# rather than only observed through end-to-end behaviour.
class Oximg::ArgvTest < Oximg::Test
  def argv(*args, **options)
    Oximg.resize_argv(*args, **options)
  end

  def test_maps_a_resize_onto_the_cli_grammar
    assert_equal ["resize", "/src/a.jpg", "750", "500", "/dst/a.jpg"],
      argv("/src/a.jpg", "/dst/a.jpg", width: 750, height: 500)
  end

  # 0 is the unconstrained axis, and 0 x 0 is the CLI's "re-encode at
  # the source's own size" — compression without a resize.
  def test_defaults_to_a_pure_re_encode
    assert_equal ["resize", "/src/a.jpg", "0", "0", "/dst/a.jpg"],
      argv("/src/a.jpg", "/dst/a.jpg")
  end

  def test_passes_the_encode_knobs
    assert_equal ["resize", "/src/a.jpg", "750", "0", "/dst/a.webp",
      "-q", "80", "-f", "webp", "--preset", "small"],
      argv("/src/a.jpg", "/dst/a.webp", width: 750, quality: 80, format: :webp, preset: :small)
  end

  # Issue #128: the per-call overrides of OXIMG_ICC and
  # OXIMG_AUTO_ROTATE, in the CLI's spelling; nil emits nothing, so the
  # environment decides.
  def test_passes_the_resize_mode
    assert_equal ["--crop"], argv("/a.jpg", "/b.jpg", width: 100, height: 100, mode: :crop)[5..]
    assert_equal ["--outside"], argv("/a.jpg", "/b.jpg", width: 100, height: 100, mode: "OUTSIDE")[5..]
    assert_equal 5, argv("/a.jpg", "/b.jpg", width: 100, height: 100, mode: nil).size
  end

  def test_passes_a_crop_anchor
    assert_equal ["--crop=top-left"],
      argv("/a.jpg", "/b.jpg", width: 100, height: 100, mode: :crop, anchor: :top_left)[5..]
    assert_equal ["--crop=bottom"],
      argv("/a.jpg", "/b.jpg", width: 100, height: 100, mode: :crop, anchor: "Bottom")[5..]
    assert_equal ["--crop=bottom-right"],
      argv("/a.jpg", "/b.jpg", width: 100, height: 100, mode: :crop, anchor: "bottom-right")[5..]
  end

  # An anchor only means something to a crop, and only the listed ones
  # exist: saying so here names the Ruby argument.
  def test_rejects_a_misplaced_or_unknown_anchor
    assert_raises(ArgumentError) { argv("/a.jpg", "/b.jpg", width: 100, height: 100, anchor: :top) }
    assert_raises(ArgumentError) do
      argv("/a.jpg", "/b.jpg", width: 100, height: 100, mode: :outside, anchor: :top)
    end
    assert_raises(ArgumentError) do
      argv("/a.jpg", "/b.jpg", width: 100, height: 100, mode: :crop, anchor: :center)
    end
    assert_raises(ArgumentError) do
      argv("/a.jpg", "/b.jpg", width: 100, height: 100, mode: :crop, anchor: :left_top)
    end
  end

  def test_rejects_a_mode_with_a_zero_axis_or_an_unknown_mode
    assert_raises(ArgumentError) { argv("/a.jpg", "/b.jpg", width: 100, mode: :crop) }
    assert_raises(ArgumentError) { argv("/a.jpg", "/b.jpg", height: 100, mode: :outside) }
    assert_raises(ArgumentError) { argv("/a.jpg", "/b.jpg", width: 100, height: 100, mode: :fill) }
  end

  def test_passes_the_icc_and_rotation_overrides
    assert_equal ["--icc", "strip", "--no-auto-rotate"],
      argv("/a.jpg", "/b.jpg", icc: :strip, auto_rotate: false)[5..]
    assert_equal ["--icc", "keep", "--auto-rotate"],
      argv("/a.jpg", "/b.jpg", icc: "KEEP", auto_rotate: true)[5..]
    assert_equal 5, argv("/a.jpg", "/b.jpg", icc: nil, auto_rotate: nil).size
  end

  def test_rejects_an_unknown_icc_mode_or_a_non_boolean_rotation
    assert_raises(ArgumentError) { argv("/a.jpg", "/b.jpg", icc: :drop) }
    assert_raises(ArgumentError) { argv("/a.jpg", "/b.jpg", auto_rotate: "false") }
    assert_raises(ArgumentError) { argv("/a.jpg", "/b.jpg", auto_rotate: 0) }
  end

  def test_env_is_validated_against_the_known_knobs
    assert_equal({}, Oximg.knob_env(nil))
    assert_equal({"OXIMG_ICC" => "0", "OXIMG_WEBP_QUALITY" => "70", "OXIMG_AUTO_ROTATE" => nil},
      Oximg.knob_env(OXIMG_ICC: "0", "OXIMG_WEBP_QUALITY" => 70, "OXIMG_AUTO_ROTATE" => nil))
    # A typo fails closed instead of being passed along and ignored.
    error = assert_raises(ArgumentError) { Oximg.knob_env("OXIMG_ICCC" => "0") }
    assert_match(/OXIMG_ICCC/, error.message)
    # Server-startup and non-OXIMG names are not per-call knobs.
    assert_raises(ArgumentError) { Oximg.knob_env("OXIMG_KEY" => "k") }
    assert_raises(ArgumentError) { Oximg.knob_env("PATH" => "/tmp") }
    assert_raises(ArgumentError) { Oximg.knob_env("OXIMG_ICC" => false) }
    assert_raises(ArgumentError) { Oximg.knob_env([["OXIMG_ICC", "0"]]) }
  end

  def test_accepts_string_and_symbol_tokens
    assert_includes argv("/a.jpg", "/b.png", format: "PNG"), "png"
    assert_includes argv("/a.jpg", "/b.jpg", preset: "jpegli"), "jpegli"
  end

  # An uploaded file is rarely named by the person calling this, and a
  # relative "-q.jpg" would reach the CLI's parser as a flag.
  def test_expands_paths_so_a_filename_cannot_read_as_a_flag
    in_tmpdir do |dir|
      Dir.chdir(dir) do
        assert_equal ["resize", File.join(Dir.pwd, "-q.jpg"), "0", "0", File.join(Dir.pwd, "out.jpg")],
          argv("-q.jpg", "out.jpg")
      end
    end
  end

  def test_accepts_anything_that_answers_to_path
    file = Struct.new(:path).new("/src/a.jpg")
    assert_equal "/src/a.jpg", argv(file, "/dst/a.jpg")[1]
  end

  def test_rejects_dimensions_that_are_not_non_negative_integers
    assert_raises(ArgumentError) { argv("/a.jpg", "/b.jpg", width: -1) }
    assert_raises(ArgumentError) { argv("/a.jpg", "/b.jpg", height: "500") }
    assert_raises(ArgumentError) { argv("/a.jpg", "/b.jpg", width: 750.0) }
  end

  def test_rejects_knobs_the_cli_would_refuse
    assert_raises(ArgumentError) { argv("/a.jpg", "/b.jpg", quality: 0) }
    assert_raises(ArgumentError) { argv("/a.jpg", "/b.jpg", quality: 101) }
    assert_raises(ArgumentError) { argv("/a.jpg", "/b.jpg", format: :gif) }
    assert_raises(ArgumentError) { argv("/a.jpg", "/b.jpg", preset: :tiny) }
  end

  def test_rejects_empty_paths
    assert_raises(ArgumentError) { argv("", "/b.jpg") }
    assert_raises(ArgumentError) { argv("/a.jpg", "  ") }
  end

  def test_maps_a_strip_onto_the_cli_grammar
    assert_equal ["strip", "/src/a.jpg", "/dst/a.jpg"],
      Oximg.strip_argv("/src/a.jpg", "/dst/a.jpg")
    assert_equal ["strip", "/src/a.jpg", "/dst/a.jpg", "--icc", "strip"],
      Oximg.strip_argv("/src/a.jpg", "/dst/a.jpg", icc: :strip)
    assert_equal ["strip", "/src/a.jpg", "/dst/a.jpg", "--icc", "keep"],
      Oximg.strip_argv("/src/a.jpg", "/dst/a.jpg", icc: "KEEP")
  end

  def test_maps_a_strip_auto_rotate_onto_the_cli_grammar
    assert_equal ["strip", "/a.jpg", "/b.jpg", "--auto-rotate"],
      Oximg.strip_argv("/a.jpg", "/b.jpg", auto_rotate: true)
    assert_equal ["strip", "/a.jpg", "/b.jpg"],
      Oximg.strip_argv("/a.jpg", "/b.jpg", auto_rotate: false)
    assert_raises(ArgumentError) { Oximg.strip_argv("/a.jpg", "/b.jpg", auto_rotate: "yes") }
  end

  def test_strip_rejects_an_unknown_icc_mode
    assert_raises(ArgumentError) { Oximg.strip_argv("/a.jpg", "/b.jpg", icc: :drop) }
    assert_raises(ArgumentError) { Oximg.strip_argv("/a.jpg", "") }
  end
end
