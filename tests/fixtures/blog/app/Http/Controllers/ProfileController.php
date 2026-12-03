<?php

namespace App\Http\Controllers;

use App\Http\Requests\ProfileUpdateRequest;
use App\Services\AvatarService;
use Illuminate\Http\Request;
use Inertia\Inertia;

class ProfileController extends Controller
{
    public function edit(Request $request)
    {
        return Inertia::render('Profile/Edit', ['user' => $request->user()]);
    }

    public function update(ProfileUpdateRequest $request, AvatarService $avatars)
    {
        $request->user()->fill($request->validated())->save();

        return to_route('profile.edit');
    }
}
