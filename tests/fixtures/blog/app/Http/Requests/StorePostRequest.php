<?php

namespace App\Http\Requests;

use Illuminate\Foundation\Http\FormRequest;
use Illuminate\Validation\Rule;

class StorePostRequest extends FormRequest
{
    public function authorize(): bool
    {
        return auth()->check();
    }

    public function rules(): array
    {
        return [
            'title' => 'required|string|max:255',
            'slug' => ['required', 'alpha_dash', 'max:255', Rule::unique('posts', 'slug')],
            'body' => ['required', 'string', 'min:20'],
            'status' => ['required', Rule::in(['draft', 'published'])],
            'published_at' => 'nullable|date_format:Y-m-d H:i:s',
            'tag_ids' => 'array|max:5',
            'tag_ids.*' => 'integer|exists:tags,id',
        ];
    }

    public function attributes(): array
    {
        return ['tag_ids' => 'tags'];
    }
}
