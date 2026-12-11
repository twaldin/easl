package router

import (
	"encoding/json"

	"github.com/twaldin/easl/easld/internal/swiftjson"
)

// decoded is a reply as a client reads it: a part the router writes as the reply is encoded
// (board.get's objects) is decoded to the generic form the rest of the reply is in.
func decoded(reply map[string]any) map[string]any {
	result, _ := reply["result"].(map[string]any)
	for k, v := range result {
		if _, ok := v.(swiftjson.Writable); ok {
			data, err := swiftjson.Encode(v, false, true)
			if err != nil {
				panic(err)
			}
			var generic any
			if err := json.Unmarshal(data, &generic); err != nil {
				panic(err)
			}
			result[k] = generic
		}
	}
	return reply
}
