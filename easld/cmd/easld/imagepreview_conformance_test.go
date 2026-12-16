package main

import (
	"encoding/json"
	"os"
	"path/filepath"
	"testing"
	"time"

	"github.com/twaldin/easl/conformance"
)

func TestImagePreviewConformance(t *testing.T) {
	dir, err := os.MkdirTemp("/tmp", "easld-preview-")
	if err != nil {
		t.Fatal(err)
	}
	defer os.RemoveAll(dir)
	wd, err := os.Getwd()
	if err != nil {
		t.Fatal(err)
	}
	suite, err := conformance.FindSuite(wd)
	if err != nil {
		t.Fatal(err)
	}
	scenarios, err := conformance.LoadScenarios(filepath.Join(suite.Dir, "scenarios"))
	if err != nil {
		t.Fatal(err)
	}
	scenarios, err = conformance.Select(scenarios, []string{"image-preview", "image-preview-raster"})
	if err != nil {
		t.Fatal(err)
	}
	srv := serve(t, filepath.Join(dir, "host"), false)
	defer srv.Close()
	report, err := suite.ReplayAll(scenarios, conformance.Options{Socket: srv.Path(), WorkDir: dir, Settle: 40 * time.Millisecond})
	if err != nil {
		t.Fatal(err)
	}
	if !report.Passed() {
		for _, result := range report.Scenarios {
			t.Errorf("%s: error=%s steps=%+v", result.Scenario, result.Error, result.Steps)
		}
	}

	t.Run("guards", func(t *testing.T) {
		data, err := os.ReadFile(filepath.Join(suite.Dir, "..", "Tests", "Fixtures", "image-preview-guards.json"))
		if err != nil {
			t.Fatal(err)
		}
		var cases []struct {
			Name   string
			Params map[string]any
			Error  string
		}
		if err := json.Unmarshal(data, &cases); err != nil {
			t.Fatal(err)
		}
		guarded := conformance.Scenario{
			Name:  "image-preview-guards",
			Files: map[string]string{"raster.png": scenarios[1].Files["raster.png"], "other/.keep": ""},
			Steps: []conformance.Step{
				{Call: "board.open", Params: map[string]any{"root": "{{root}}/other"}, Save: "other"},
				{Call: "object.create", Params: map[string]any{
					"board": "{{board}}", "type": "image", "props": map[string]any{"path": "old.png"},
					"frame": map[string]any{"x": 0, "y": 0, "w": 400, "h": 200},
				}, Save: "image", Expect: map[string]any{"response.ok": true}},
				{Call: "object.update", Params: map[string]any{"id": "{{image.object.id}}", "props": map[string]any{"path": "raster.png"}}, Save: "current"},
				{Call: "board.get", Params: map[string]any{"board": "{{board}}"}, Save: "snapshot"},
			},
		}
		for _, test := range cases {
			test.Params["id"] = "{{image.object.id}}"
			test.Params["maxPixels"] = 64
			want := map[string]any{"eventCount": 0}
			if test.Error != "" {
				want["response.ok"] = false
				want["response.error.code"] = test.Error
			} else {
				want["response.ok"] = true
				want["response.result.kind"] = "preview"
				want["response.result.width"] = 64
				if opening, given := test.Params["opening"]; given {
					want["response.result.opening"] = opening
				}
			}
			guarded.Steps = append(guarded.Steps, conformance.Step{
				Call: "image.preview", Params: test.Params, Expect: want, Note: test.Name,
			})
		}
		records, err := conformance.RunScenario(guarded, conformance.Options{
			Socket: srv.Path(), WorkDir: dir, Settle: 40 * time.Millisecond, Schema: suite.Schema,
		})
		if err != nil {
			t.Fatal(err)
		}
		for _, record := range records {
			if len(record.Unsubscribed) != 0 {
				t.Errorf("%s sent events to an unsubscribed connection: %v", record.Step, record.Unsubscribed)
			}
		}
	})
}
