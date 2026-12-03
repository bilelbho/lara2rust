<?php

namespace App\Http\Requests;

use Illuminate\Foundation\Http\FormRequest;
use Illuminate\Validation\Rule;

class UpdatePostRequest extends FormRequest
{
    public function authorize(): bool
    {
        return $this->user()->can('update', $this->route('post'));
    }

    public function rules(): array
    {
        return [
            'title' => 'sometimes|required|string|max:255',
            'slug' => ['sometimes', 'required', 'alpha_dash', Rule::unique('posts')->ignore($this->post)],
            'body' => 'sometimes|required|string',
            'featured' => 'boolean',
        ];
    }

    public function messages(): array
    {
        return ['slug.unique' => 'That slug is taken.'];
    }
}
